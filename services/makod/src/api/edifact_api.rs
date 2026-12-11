//! REST API for submitting raw EDIFACT messages directly to makod.
//!
//! This provides an HTTP alternative to AS4 transport: operators can POST a
//! raw EDIFACT interchange (or single message) and receive a structured JSON
//! response describing how each message was parsed and routed.
//!
//! ## Endpoints
//!
//! ### `POST /edifact`
//!
//! Submit a raw EDIFACT interchange or single message.
//!
//! **Request**
//! - `Content-Type: text/plain; charset=utf-8` (or `application/octet-stream`)
//! - Body: raw EDIFACT bytes (UNB envelope optional; bare UNH…UNT also accepted)
//!
//! **Response `200 OK`** — at least one message parsed and routed successfully:
//! ```json
//! {
//!   "accepted": 1,
//!   "rejected": 0,
//!   "messages": [
//!     {
//!       "message_type": "UTILMD",
//!       "pid": 55001,
//!       "workflow": "GpkeSupplierChange",
//!       "status": "routed"
//!     }
//!   ]
//! }
//! ```
//!
//! **Response `422 Unprocessable Entity`** — body was received but no message
//! was accepted (a syntax error, a missing Prüfidentifikator, or a workflow
//! command that failed, in every message):
//! ```json
//! { "accepted": 0, "rejected": 1, "messages": [{ "status": "parse_error", "error": "…" }] }
//! ```
//!
//! **Response `400 Bad Request`** — empty body.
//!
//! ## Notes
//!
//! - When an [`EdifactIngestDispatcher`][crate::ingest_dispatcher::EdifactIngestDispatcher]
//!   is wired into `EdifactApiState::dispatcher`, workflow dispatch is executed
//!   immediately after routing for every `Routed` message. A message whose
//!   workflow command fails has not landed: it is dead-lettered (§ 147 AO /
//!   GoBD), exactly as the AS4 door records it, and answered `"status":
//!   "dispatch_failed"` with the error, counted as rejected. The gateway
//!   redelivers it; a response saying `"routed"` would tell it not to.
//! - A `pid` of `null` means the message was parsed successfully but carries no
//!   recognised Prüfidentifikator (e.g. CONTRL, APERAK without BGM).
//! - An unknown `pid` (not registered in the `PidRouter`) returns `status:
//!   "unknown_pid"` rather than `"routed"`. The message is still accepted.

use std::sync::Arc;

use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use edi_energy::{AnyMessage, EdiEnergyMessage as _, Platform};
use mako_engine::{
    dead_letter::{AuditContext, DeadLetterReason, DeadLetterSink},
    ids::TenantId,
    marktrolle::Marktrolle,
    partner::{CommunicationChannel, PartnerRecord, PartnerStore as _},
    pid_router::PidRouter,
    store_slatedb::SlateDbPartnerStore,
    types::MarktpartnerCode,
};
use mako_service::Json;
use serde::Serialize;
use utoipa::ToSchema;

use crate::cedar_authz::{CedarAuthorizer, IngestResource};

// ── Shared state ─────────────────────────────────────────────────────────────

/// Shared state for the EDIFACT REST API.
pub struct EdifactApiState {
    pub platform: Arc<Platform>,
    pub pid_router: PidRouter,
    /// Our own MP-IDs → Sparte, for commodity-aware routing of Sparte-split
    /// shared PIDs (INSRPT 23001, and the WiM Gas device processes that reuse the
    /// Strom ORDERS/ORDRSP PIDs). The UNB DE0010 recipient MP-ID is the
    /// authoritative Sparte signal — identical to `ContrlAckService`.
    pub mp_id_registry: Arc<crate::core::party_registry::MpIdRegistry>,
    /// Cedar-based authorization engine for all protected endpoints.
    pub cedar: Arc<CedarAuthorizer>,
    /// Maximum allowed request body size in bytes.
    /// Applied to `POST /edifact` via [`DefaultBodyLimit`].
    pub max_body_bytes: usize,
    /// Partner store for automatic PARTIN upserts.
    ///
    /// When `Some`, every valid inbound PARTIN message (PIDs 37000–37014) is
    /// automatically extracted and upserted into the partner directory — no ERP
    /// integration or manual `PUT /admin/partners/{mp_id}` required.
    ///
    /// `None` disables auto-upsert (e.g. in unit tests or read-only contexts).
    pub partner_store: Option<Arc<SlateDbPartnerStore>>,
    /// Tenant identifier for partner store writes.
    pub tenant_id: TenantId,
    /// Dead-letter sink for § 147 AO / GoBD audit records.
    ///
    /// Every rejected, unroutable, or test-flagged message must produce a
    /// structured dead-letter record.  Use `LogDeadLetterSink` for production
    /// (logs structured `tracing::warn!`) or the SlateDB-backed sink for
    /// durable persistence.
    pub dl_sink: std::sync::Arc<dyn DeadLetterSink>,
    /// Phase 2 ingest dispatcher.
    ///
    /// When `Some`, every routed message is forwarded to the domain workflow
    /// process after classification.  When `None`, ingest stops at classification
    /// (Phase 1 only — useful in read-only / test contexts).
    pub dispatcher: Option<Arc<crate::ingest_dispatcher::EdifactIngestDispatcher>>,
    /// Gas CONTRL Empfangsbestätigung emitter (CONTRL AHB 1.0 Kap. 1.2).
    ///
    /// When `Some`, a CONTRL (UCI=7) is enqueued for every inbound Gas interchange
    /// that contains at least one non-CONTRL, non-APERAK message. Required for
    /// regulatory compliance with the mandatory 6-hour CONTRL obligation.
    ///
    /// `None` disables CONTRL emission (e.g. in read-only / test contexts without
    /// an outbox store).
    pub contrl_ack: Option<Arc<crate::contrl_ack::ContrlAckService>>,
}

impl EdifactApiState {
    /// Bind one set of NAD party facts for the conformance report and workflow.
    pub(crate) async fn bind_partner_facts(&self, msg: &mut AnyMessage, at: time::OffsetDateTime) {
        let mut partners = self.mp_id_registry.partner_context(msg);
        let master = self.dispatcher.as_ref().and_then(|d| d.market_directory());
        for (qualifier, facts) in [("MS", &mut partners.sender), ("MR", &mut partners.receiver)] {
            let Some(id) = crate::adapters::message_party(msg, qualifier) else {
                continue;
            };
            if self.mp_id_registry.is_own_mp_id(id) {
                continue;
            }
            if let Some(master) = master {
                let Ok(id) = id.parse() else { continue };
                match master.get_partner_validation_facts(&id).await {
                    Ok(Some(record)) if record.updated_at <= at => {
                        facts.role = record
                            .marktrolle
                            .and_then(|r| crate::party_registry::ahb_rolle(r.as_wire()))
                            .map(str::to_owned);
                        facts.sector = record.sparte.map(|s| match s {
                            mako_markt::domain::Sparte::Strom => edi_energy::profile::Sparte::Strom,
                            mako_markt::domain::Sparte::Gas => edi_energy::profile::Sparte::Gas,
                        });
                    }
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, "marktd partner facts unavailable"),
                }
            } else if let Some(store) = &self.partner_store {
                match store.get(self.tenant_id, &MarktpartnerCode::from(id)).await {
                    Ok(Some(record)) if record.mp_id.as_str() == id => {
                        *facts = partner_facts_at(&record, at)
                    }
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, "PARTIN partner facts unavailable"),
                }
            }
        }
        msg.set_partner_context(partners);
        msg.set_reference_date(mako_fristen::berlin_date(at));
    }

    /// Store the declared facts of a conforming PARTIN from the named interchange sender.
    pub(crate) async fn store_partin(
        &self,
        msg: &AnyMessage,
        sender: &str,
        at: time::OffsetDateTime,
    ) {
        if let (AnyMessage::Partin(partin), Some(store)) = (msg, self.partner_store.as_ref())
            && crate::adapters::message_party(msg, "MS") == Some(sender)
            && let Some(record) = partin_to_partner_record(partin, at)
            && let Err(error) = store.upsert(self.tenant_id, &record).await
        {
            tracing::warn!(%error, "PARTIN facts could not be stored");
        }
    }

    /// Resolve the workflow name for `pid`, preferring the commodity-specific
    /// route when the interchange recipient's Sparte is known. See the free
    /// [`resolve_workflow`] function for the routing rules.
    #[must_use]
    pub fn resolve_workflow(&self, pid: u32, recipient_mp_id: &str) -> Option<&str> {
        resolve_workflow(&self.pid_router, &self.mp_id_registry, pid, recipient_mp_id)
    }
}

/// A current directory record can speak only for receipts at or after its effective and recording times.
fn partner_facts_at(
    record: &PartnerRecord,
    at: time::OffsetDateTime,
) -> edi_energy::profile::PartyFacts {
    use edi_energy::profile::{PartyFacts, Sparte};
    if record.updated_at > at || record.valid_from.is_some_and(|start| start > at) {
        return PartyFacts::default();
    }
    let role = match record.roles.as_slice() {
        [one] => crate::party_registry::ahb_rolle(one.as_code()).map(str::to_owned),
        _ => None,
    };
    let sector = record.sector.map(|value| match value {
        mako_engine::types::Sparte::Strom => Sparte::Strom,
        mako_engine::types::Sparte::Gas => Sparte::Gas,
    });
    PartyFacts { role, sector }
}

/// Resolve the workflow name for `pid`, preferring the commodity-specific route
/// when the interchange recipient's Sparte is known.
///
/// The recipient MP-ID (UNB DE0010) is one of our own parties, and every
/// `[[party]]` covers exactly one Sparte (Allgemeine Festlegungen Kap. 2.13) — the authoritative Sparte
/// signal (identical to [`ContrlAckService`](crate::contrl_ack::ContrlAckService)).
/// PIDs split by commodity via [`PidRouter::register_with_sparte`] (INSRPT 23001,
/// and the WiM Gas Gerätewechsel/Geräteübernahme processes that reuse the Strom
/// ORDERS/ORDRSP PIDs) then resolve to the correct per-Sparte workflow. For a
/// `Both` (Sparte-neutral own party) or unknown recipient, the unambiguous
/// [`PidRouter::route`] table is used. `route_with_sparte` itself falls back to
/// that same table when a PID has no commodity-specific entry, so this is safe
/// for the overwhelming majority of PIDs that are not Sparte-split.
#[must_use]
pub fn resolve_workflow<'a>(
    router: &'a PidRouter,
    registry: &crate::core::party_registry::MpIdRegistry,
    pid: u32,
    recipient_mp_id: &str,
) -> Option<&'a str> {
    use crate::core::party_registry::RoleSparte;
    use mako_engine::types::Sparte;
    match registry.sparte_of(recipient_mp_id) {
        Some(RoleSparte::Strom) => router.route_with_sparte(pid, Sparte::Strom),
        Some(RoleSparte::Gas) => router.route_with_sparte(pid, Sparte::Gas),
        Some(RoleSparte::Both) | None => router.route(pid),
    }
}

/// The Prüfidentifikator `msg` is routed by — `None` for a Quittung.
///
/// A PID is owned per message type, and the router is keyed on the PID alone,
/// so a message type that carries none must never reach it. An APERAK carries
/// no Prüfidentifikator: the APERAK AHB 1.1 tabulates it by Ausprägung,
/// Fehlermeldung and Anerkennungsmeldung (Kap. 3, S. 26), and its `BGM` DE 1004
/// is a Dokumentennummer. Read as a PID, a Dokumentennummer `29001` routed the
/// APERAK to the owner of COMDIS 29001 „Ablehnung REMADV". A CONTRL carries
/// none either. Both are recorded through the Quittung notices instead.
pub(crate) fn routing_pid(msg: &AnyMessage) -> Option<mako_engine::ids::Pid> {
    if is_quittung(msg) {
        return None;
    }
    msg.detect_pruefidentifikator()
        .ok()
        .and_then(|p| mako_engine::ids::Pid::from_u32(p.as_u32()))
}

/// Whether `msg` is an APERAK or a CONTRL.
pub(crate) fn is_quittung(msg: &AnyMessage) -> bool {
    matches!(
        msg.try_message_type(),
        Some(edi_energy::MessageType::Aperak | edi_energy::MessageType::Contrl)
    )
}

// ── Response types ────────────────────────────────────────────────────────────

#[derive(Serialize, ToSchema)]
pub struct IngestResponse {
    /// Number of messages that were parsed and routed (or had a known PID).
    #[schema(example = 2)]
    pub accepted: usize,
    /// Number of messages that could not be parsed at all.
    #[schema(example = 0)]
    pub rejected: usize,
    pub messages: Vec<MessageResult>,
}

#[derive(Serialize, ToSchema)]
pub struct MessageResult {
    /// EDIFACT message type, e.g. `"UTILMD"`, `"MSCONS"`, `"APERAK"`.
    /// `null` when the message type could not be determined (parse error).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "UTILMD")]
    pub message_type: Option<String>,

    /// The Prüfidentifikator extracted from the BGM segment, if present.
    /// `null` for message types that carry no PID (e.g. CONTRL).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = 55001)]
    pub pid: Option<u32>,

    /// Workflow name from the `PidRouter`, if the PID is registered.
    /// `null` when `pid` is `null` or when the PID is not registered.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "gpke-lieferbeginn")]
    pub workflow: Option<String>,

    /// Routing outcome for this message.
    pub status: MessageStatus,

    /// UUID of the process that was spawned or resumed.
    ///
    /// Matches the `subject` of the `de.mako.engine.process.initiated` CloudEvent
    /// sent to the ERP webhook. Present only when `status == "routed"` and
    /// Phase 2 dispatch succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "3181967a-02d1-4d0e-9105-0cc46f3b25c9")]
    pub process_id: Option<String>,

    /// Marktlokations-ID extracted from the message (LOC+Z16), if present.
    ///
    /// Use this to correlate the ingest response with the corresponding
    /// command API call (`gpke.lieferbeginn.bestaetigen` etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "51238696012")]
    pub malo_id: Option<String>,

    /// Human-readable error, present when `status` is `"parse_error"` or
    /// `"dispatch_failed"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    /// Parsed and matched to a registered workflow.
    Routed,
    /// Parsed successfully; PID present but not registered in PidRouter.
    UnknownPid,
    /// Parsed successfully; this message type carries no Prüfidentifikator by
    /// design — a CONTRL (the EDIFACT syntax acknowledgement) or an APERAK; the
    /// AHB of neither publishes a PID.
    NoPid,
    /// Parsed successfully, but `NAD+MS` or `NAD+MR` is absent.
    ///
    /// Allgemeine Festlegungen V6.1d Kap. 2.13 identifies the *fachliche* sender
    /// and receiver on message level in those two segments and applies that
    /// "für alle EDI@Energy EDIFACT Nachrichten und -dateien einheitlich".
    /// Both are load-bearing: the sender is the address of the answer and the
    /// APERAK, the receiver decides which of the operator's own MP-IDs — hence
    /// which Sparte and which Marktrolle — was addressed. A message missing
    /// either is refused rather than processed against substituted blanks.
    MissingParty,
    /// Parsed successfully, but the Prüfidentifikator is **missing** from a
    /// message type that must carry one.
    ///
    /// A defect, not a routing gap: without a PID nothing can be routed, no
    /// APERAK can name a process, and the message would otherwise be discarded
    /// behind a `200 OK`. Counted as rejected and dead-lettered, so the loss is
    /// visible rather than silent.
    MissingPid,
    /// Could not be parsed at all.
    ParseError,
    /// Parsed and routed, but the workflow command failed — no process holds
    /// the message. Dead-lettered and counted as rejected, so the sender
    /// redelivers it.
    DispatchFailed,
}

impl MessageStatus {
    /// Classify one parsed message from its Prüfidentifikator and the workflow
    /// the router resolved for it.
    ///
    /// Shared by both ingest doors, so they cannot drift: both distinguish
    /// [`MessageStatus::NoPid`] from [`MessageStatus::MissingPid`] and
    /// dead-letter the second. A door that called every PID-less message
    /// `NoPid` would count a UTILMD whose `RFF+Z13` never parsed as accepted,
    /// and drop it with no § 147 AO record.
    #[must_use]
    pub(crate) fn classify(
        msg: &AnyMessage,
        pid: Option<mako_engine::ids::Pid>,
        workflow: Option<&str>,
    ) -> Self {
        // CONTRL is the EDIFACT syntax acknowledgement, and the one message type
        // that carries neither a Prüfidentifikator nor a `NAD` — it is a
        // UN/EDIFACT service message rather than an EDI@Energy business one.
        // For every other type, a missing PID or a missing party is a defect
        // rather than a shape.
        let is_contrl = matches!(
            msg.try_message_type(),
            Some(edi_energy::MessageType::Contrl)
        );
        if !is_contrl && Self::missing_party(msg).is_some() {
            return Self::MissingParty;
        }
        match (pid, workflow) {
            (None, _) if is_quittung(msg) => Self::NoPid,
            (None, _) => Self::MissingPid,
            (Some(_), Some(_)) => Self::Routed,
            (Some(_), None) => Self::UnknownPid,
        }
    }

    /// Which `NAD` qualifier is absent or blank, if either is.
    ///
    /// `"MS"` is reported before `"MR"` when both are missing: the sender is
    /// the one an operator has to chase, because without it there is nobody to
    /// answer.
    #[must_use]
    pub(crate) fn missing_party(msg: &AnyMessage) -> Option<&'static str> {
        if msg.nad_sender().is_none_or(str::is_empty) {
            return Some("MS");
        }
        if msg.nad_receiver().is_none_or(str::is_empty) {
            return Some("MR");
        }
        None
    }

    /// `true` when this status means the message was accepted at the transport
    /// and then lost — the set the ingest doors dead-letter and do not
    /// dispatch.
    #[must_use]
    pub(crate) fn is_unroutable(self) -> bool {
        matches!(
            self,
            Self::UnknownPid | Self::MissingPid | Self::MissingParty
        )
    }

    /// `true` when the message did not land and the sender must resend it.
    #[must_use]
    pub(crate) fn is_rejected(self) -> bool {
        matches!(
            self,
            Self::ParseError | Self::MissingPid | Self::DispatchFailed
        )
    }
}

/// Reject an Übertragungsdatei carrying a syntax error: dispatch none of its
/// messages, record each, and owe one CONTRL naming the
/// broken ones.
///
/// CONTRL AHB 1.0 Kap. 1.2 / 1.3: a syntax error rejects the whole file —
/// none of its Geschäftsvorfälle is processed — and the CONTRL either
/// confirms the file or rejects it whole. Where [`syntaxpruefung`] can place
/// every fault on a message, the CONTRL is the Kap. 3 „Syntaxfehlermeldung
/// in der Nachricht" (`UCI` 4, `SG1 UCM` per broken message, `SG2 UCS` /
/// `UCD`); otherwise it is the interchange-level Syntaxfehlermeldung. Both
/// Sparten owe it; in Gas it replaces the Empfangsbestätigung.
///
/// [`syntaxpruefung`]: crate::contrl_ack::syntaxpruefung
pub(crate) async fn reject_broken_interchange(
    state: &EdifactApiState,
    contrl_ack: Option<&crate::contrl_ack::ContrlAckService>,
    edifact: &[u8],
    results: &[Result<AnyMessage, edi_energy::Error>],
    msg_id: &str,
    received_at: time::OffsetDateTime,
    receipt: &str,
) -> Result<(), mako_engine::error::EngineError> {
    use mako_engine::dead_letter::{AuditContext, DeadLetterReason};
    // The `UNB` is read off the bytes: the parser refuses the whole file once a
    // message in it does not tokenize, and the CONTRL still needs its parties.
    let header = state.platform.parse_interchange_header(edifact).ok();
    let context = || {
        match &header {
            Some(h) => AuditContext::from_interchange(&h.sender_id, &h.receiver_id, &h.control_ref),
            None => AuditContext::now(),
        }
        .with_message_ref(msg_id)
        .with_tenant_id(state.tenant_id.to_string())
    };
    // § 147 AO / GoBD: every message of the file leaves a record — the
    // broken ones with their parse error, the readable ones with the
    // reason they were not processed either.
    for result in results {
        let (message, message_type) = match result {
            Err(e) => (
                format!("EDIFACT parse error: {e}"),
                "UNPARSEABLE".to_owned(),
            ),
            Ok(m) => (
                "interchange_rejected: the Übertragungsdatei carries a syntax error \
                 in another message, so none of its messages is processed \
                 (CONTRL AHB 1.0 Kap. 1.2)"
                    .to_owned(),
                m.try_message_type()
                    .map(|t| t.to_string())
                    .unwrap_or_default(),
            ),
        };
        state
            .dl_sink
            .reject(&DeadLetterReason::ProcessingError {
                message,
                context: context().with_message_type(message_type.as_str()),
            })
            .await?;
    }
    tracing::warn!(
        message_ref = %msg_id,
        messages = results.len(),
        broken = results.iter().filter(|r| r.is_err()).count(),
        "ingest: Übertragungsdatei with a syntax error — no message dispatched, \
         CONTRL Syntaxfehlermeldung owed",
    );

    let (Some(contrl_svc), Some(header)) = (contrl_ack, header.as_ref()) else {
        return Ok(());
    };
    let sent = match crate::contrl_ack::syntaxpruefung(edifact, results) {
        crate::contrl_ack::Syntaxpruefung::Nachrichten(fehler) => {
            contrl_svc
                .emit_message_syntax_errors(edifact, header, &fehler, received_at, receipt)
                .await
        }
        crate::contrl_ack::Syntaxpruefung::Uebertragungsdatei(code) => {
            contrl_svc
                .emit_syntax_error(edifact, header, code, received_at, receipt)
                .await
        }
        crate::contrl_ack::Syntaxpruefung::Fehlerfrei => Ok(()),
    };
    if let Err(e) = sent {
        state
            .dl_sink
            .reject(&DeadLetterReason::ProcessingError {
                message: format!("contrl_syntaxfehler_failed: {e}"),
                context: context().with_message_type("CONTRL"),
            })
            .await?;
    }
    Ok(())
}

/// Record a Phase-2 dispatch failure as a dead letter (§ 147 AO / GoBD).
///
/// Shared by both ingest doors. A failed dispatch is the message's last chance:
/// on the AS4 door the dedup entry is already durable, so the sender's retries
/// come back as duplicates, and on `/edifact` nothing else records the message.
/// Without this entry it is simply gone — the same reason the parse-error and
/// unknown-PID paths dead-letter.
///
/// # Errors
///
/// The sink's error when the record could not be written.
pub(crate) async fn dead_letter_dispatch_failure(
    sink: &dyn DeadLetterSink,
    context: AuditContext,
    workflow: &str,
    error: &mako_engine::error::EngineError,
) -> Result<(), mako_engine::error::EngineError> {
    sink.reject(&DeadLetterReason::ProcessingError {
        message: format!("dispatch_failed: workflow {workflow}: {error}"),
        context,
    })
    .await
}

/// Distinct condition numbers whose verdict depends on unavailable partner data.
pub(crate) fn missing_partner_conditions(
    report: &edi_energy::EdiEnergyReport,
) -> std::collections::BTreeSet<&str> {
    report
        .iter_issues()
        .filter_map(|issue| issue.context_get("missing_context"))
        .flat_map(|ids| ids.split(','))
        .filter(|id| !id.is_empty())
        .collect()
}

/// Validate one routed message against its own release profile and record the
/// outcome; returns `true` when it conforms.
///
/// # Why this is at the boundary
///
/// 36 of the 66 adapter registries ask `adapters::ahb_verdict` and put the
/// answer on their command; the other 30 — mostly the answer-PID adapters,
/// whose messages publish no AHB Anwendungsfall — never validate at all.
/// Emitting `makod_validation_failed_total` from inside the adapters would
/// therefore count adapter invocations rather than messages, and would report
/// nothing for whole families. Here it is exactly once per inbound message,
/// with the message's real type and release as labels.
///
/// A message whose release has no registered profile is **not** counted: that
/// is "there was no rule to break", not "the message broke a rule", and it is
/// the normal shape for an answer PID.
///
/// # The findings, by class
///
/// Every finding is also counted on its own, by the rule-id family it carries
/// (`makod_inbound_findings_total{class}`: `MIG`, `AHB`, `FMT`), and a
/// Formatbedingung finding by its number as well
/// (`makod_formatbedingung_findings_total{bedingung}`) — warnings included,
/// since that is the severity a Formatbedingung finding has. The full rule id
/// belongs in the log because its cardinality is unbounded.
///
/// A class the door does not refuse is recorded, not enforced: the message
/// still reaches its workflow, and whether to answer it with an Ablehnung, a
/// negative APERAK, or nothing at all is the decision the families that model
/// `validation_passed` already make.
pub(crate) fn record_ahb_conformance(msg: &AnyMessage) -> bool {
    let Some(report) = crate::adapters::ahb_pruefung(msg) else {
        return false;
    };
    let message_type = msg
        .try_message_type()
        .map_or("unknown", edi_energy::MessageType::as_str);
    let missing = missing_partner_conditions(&report);
    if !missing.is_empty() {
        tracing::info!(message_type, message_ref = msg.message_ref(), conditions = ?missing,
            "AHB validation lacks partner facts");
    }
    let metrics = mako_engine::metrics::EngineMetrics::global();
    let mut format_rules: Vec<&str> = Vec::new();
    for (klasse, issue) in crate::adapters::ahb_findings(&report) {
        metrics.inbound_finding(klasse.label(), message_type);
        if let Some(rule) = issue.rule_id()
            && let Some(bedingung) = crate::ingest_dispatcher::Fehlerklasse::formatbedingung(rule)
        {
            metrics.formatbedingung_finding(message_type, bedingung);
            format_rules.push(rule);
        }
    }
    if !format_rules.is_empty() {
        tracing::info!(
            message_type,
            message_ref = %msg.message_ref(),
            rules = %format_rules.join(", "),
            "inbound message breaks a Formatbedingung",
        );
    }
    if report.is_valid() {
        return true;
    }
    let release = msg
        .detect_release()
        .map_or("unknown", edi_energy::Release::as_str);
    metrics.validation_failed(message_type, release);
    tracing::warn!(
        message_type,
        release,
        message_ref = %msg.message_ref(),
        errors = %report
            .errors()
            .iter()
            .map(|e| format!("{e}"))
            .collect::<Vec<_>>()
            .join("; "),
        "inbound message does not conform to its AHB profile",
    );
    false
}

/// The dead-letter record for a message [`MessageStatus::is_unroutable`]
/// refused, and the `result` label its metric carries.
///
/// Shared by both ingest doors so a new unroutable status cannot be recorded
/// under one reason on `POST /edifact` and another over AS4 — the drift that
/// made the AS4 door accept PID-less messages the REST door dead-lettered.
///
/// The third value is the answer the refusal owes, to be written with the
/// record ([`DeadLetterSink::reject_answered`]): a Prüfidentifikator no
/// Marktrolle of this deployment processes is refused with `Z31`
/// „Geschäftsvorfall wird vom Empfänger zurückgewiesen" — „Entsprechend seiner
/// Marktrolle verarbeitet der Empfänger Geschäftsvorfälle mit dem angegebenen
/// Prüfidentifikator nicht" (APERAK AHB 1.1 Kap. 4.3, S. 42), in both Sparten,
/// since a Verarbeitbarkeitsfehler is the one result Gas reports too (Kap. 2.3,
/// S. 21). A missing PID is a syntax fault the CONTRL answers (Kap. 2.1.2,
/// footnote 3, S. 10–11), a missing party leaves nobody to answer, and an
/// APERAK or a CONTRL is never answered with an APERAK (§ 2, S. 9).
pub(crate) fn unroutable_rejection(
    status: MessageStatus,
    msg: &AnyMessage,
    pid: mako_engine::ids::Pid,
    context: AuditContext,
    tenant_id: TenantId,
    received_at: time::OffsetDateTime,
) -> (
    DeadLetterReason,
    &'static str,
    Vec<mako_engine::outbox::OutboxMessage>,
) {
    match status {
        MessageStatus::MissingParty => (
            DeadLetterReason::MissingInterchangeParty {
                // `classify` only returns this status when one is missing.
                qualifier: MessageStatus::missing_party(msg).unwrap_or("MS"),
                context,
            },
            "missing_interchange_party",
            Vec::new(),
        ),
        MessageStatus::UnknownPid => (
            DeadLetterReason::UnknownPid { pid, context },
            "unknown_pid",
            z31_answer(msg, pid, tenant_id, received_at)
                .into_iter()
                .collect(),
        ),
        _ => (
            DeadLetterReason::UnknownPid { pid, context },
            "unknown_pid",
            Vec::new(),
        ),
    }
}

/// Persist an unroutable message with its addressed answer and receipt-based delivery window.
pub(crate) async fn record_unroutable(
    state: &EdifactApiState,
    msg: &AnyMessage,
    status: MessageStatus,
    pid: mako_engine::ids::Pid,
    context: AuditContext,
    received_at: time::OffsetDateTime,
    receipt_key: &str,
) -> Result<(), mako_engine::error::EngineError> {
    use mako_engine::{
        deadline::Deadline, event_store::CorrelationEntry, ids::ProcessIdentity, types::Sparte,
        version::WorkflowId,
    };
    let (reason, result, answers) =
        unroutable_rejection(status, msg, pid, context, state.tenant_id, received_at);
    mako_engine::metrics::EngineMetrics::global().inbound_received(pid.as_u32(), result);
    let Some(answer) = answers.first() else {
        return state.dl_sink.reject(&reason).await;
    };
    let sector = match msg
        .nad_receiver()
        .and_then(|mp| state.mp_id_registry.sparte_of(mp))
    {
        Some(crate::party_registry::RoleSparte::Gas) => Sparte::Gas,
        Some(crate::party_registry::RoleSparte::Strom) => Sparte::Strom,
        _ if crate::contrl_ack::message_is_gas(msg) => Sparte::Gas,
        _ => Sparte::Strom,
    };
    let workflow = WorkflowId::new(
        "aperak",
        crate::ingest_dispatcher::detect_format_version(msg).as_str(),
    );
    let receipt = CorrelationEntry {
        tenant_id: state.tenant_id,
        tag: receipt_key.to_owned(),
        process_id: answer.process_id,
        identity: ProcessIdentity::new(answer.process_id, state.tenant_id, workflow.clone()),
    };
    let window = crate::ingest_dispatcher::aperak_window(
        msg.try_message_type(),
        sector,
        pid.as_u32(),
        received_at,
    )
    .map(|w| {
        Deadline::new(
            answer.stream_id.clone(),
            answer.process_id,
            state.tenant_id,
            workflow,
            w.label,
            w.due_at,
        )
    });
    state
        .dl_sink
        .reject_answered(&reason, &answers, window.as_slice(), Some(&receipt))
        .await
}

/// The `Z31` Verarbeitbarkeitsfehlermeldung for a message whose
/// Prüfidentifikator this deployment does not process.
fn z31_answer(
    msg: &AnyMessage,
    pid: mako_engine::ids::Pid,
    tenant_id: TenantId,
    received_at: time::OffsetDateTime,
) -> Option<mako_engine::outbox::OutboxMessage> {
    fehlermeldung_ohne_prozess(
        msg,
        mako_engine::erc::codes::Z31,
        format!("Prüfidentifikator {pid} wird von diesem Empfänger nicht verarbeitet"),
        tenant_id,
        received_at,
    )
}

/// A Verarbeitbarkeitsfehlermeldung `code` answering `msg` as an outbox entry
/// no process owns, like an interchange-level CONTRL.
///
/// `None` for an APERAK or a CONTRL, which no APERAK answers (APERAK AHB 1.1
/// Kap. 2, S. 9), and for a message naming no `NAD+MS` / `NAD+MR` to answer.
pub(crate) fn fehlermeldung_ohne_prozess(
    msg: &AnyMessage,
    code: &str,
    reason: String,
    tenant_id: TenantId,
    received_at: time::OffsetDateTime,
) -> Option<mako_engine::outbox::OutboxMessage> {
    if matches!(
        msg.try_message_type(),
        Some(edi_energy::MessageType::Aperak | edi_energy::MessageType::Contrl) | None
    ) {
        return None;
    }
    let (own, sender) = (msg.nad_receiver()?, msg.nad_sender()?);
    let payload =
        mako_engine::payload::AperakPayload::fehler(own, sender, msg.message_ref(), code, reason);
    Some(aperak_ohne_prozess(
        &payload,
        sender,
        tenant_id,
        received_at,
    ))
}

/// An APERAK `payload` to `recipient` as an outbox entry no process owns.
pub(crate) fn aperak_ohne_prozess(
    payload: &mako_engine::payload::AperakPayload,
    recipient: &str,
    tenant_id: TenantId,
    received_at: time::OffsetDateTime,
) -> mako_engine::outbox::OutboxMessage {
    use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId};
    let process_id = ProcessId::new();
    let pending = mako_engine::outbox::PendingOutbox::typed(recipient, payload);
    let mut answer = mako_engine::outbox::OutboxMessage::new(
        StreamId::for_process(tenant_id, &process_id),
        process_id,
        tenant_id,
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        pending.message_type,
        pending.recipient,
        pending.payload,
    );
    answer.occurred_at = Some(received_at);
    answer
}

// ── Auth middleware ───────────────────────────────────────────────────────────

/// Bearer-token authentication middleware.
///
/// All routes require `Authorization: Bearer <token>`. The token is verified
/// via the Cedar authorizer's constant-time key comparison.
async fn require_bearer_auth(
    State(state): State<Arc<EdifactApiState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let identity = match state.cedar.authenticate(request.headers()) {
        Some(id) => id,
        None => return mako_service::ApiError::Unauthorized.into_response(),
    };

    // Authorization for EDIFACT ingest uses the instance tenant.
    if !state.cedar.authorize_ingest(
        &identity,
        &IngestResource {
            tenant: &state.tenant_id.to_string(),
        },
    ) {
        return mako_service::ApiError::forbidden("EDIFACT ingest permission denied")
            .into_response();
    }

    next.run(request).await
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build the axum sub-router for EDIFACT REST ingress.
///
/// Mount at the application root or under a path prefix:
/// ```rust,ignore
/// app.merge(edifact_api::router(state));
/// // or
/// app.nest("/api/v1", edifact_api::router(state));
/// ```
pub fn router(state: Arc<EdifactApiState>) -> Router {
    Router::new()
        .route("/edifact", post(ingest_edifact))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_bearer_auth,
        ))
        .layer(DefaultBodyLimit::max(state.max_body_bytes))
        .with_state(state)
}

// ── PARTIN partner extraction ─────────────────────────────────────────────────

/// Build a [`PartnerRecord`] from a parsed `PartinMessage`.
///
/// Read the sender, its application case and its stated start of validity from PARTIN.
pub(crate) fn partin_to_partner_record(
    msg: &edi_energy::messages::partin::PartinMessage,
    received_at: time::OffsetDateTime,
) -> Option<PartnerRecord> {
    let sender = msg.sender()?;
    let mp_id_str = sender.party_id.as_deref().filter(|s| !s.is_empty())?;

    // A `COM` segment on an inbound PARTIN is the counterparty telling us where
    // to send their messages — which is what PARTIN is for, and also the most
    // exposed of the three paths that can set a delivery endpoint. Contact data
    // is stored as given; a delivery channel that is not on a secure transport
    // is dropped, because accepting it would let a counterparty's own message
    // direct their regulated traffic, and a MaLo-ID callback, over plaintext.
    // The rest of the record still lands: refusing it wholesale would discard
    // legitimate contact updates over one bad channel.
    let channels: Vec<CommunicationChannel> = msg
        .com_segments()
        .iter()
        .filter_map(|c| {
            let number = c.number.as_deref()?.to_owned();
            let qualifier = c.channel.as_deref()?.to_owned();
            if crate::preflight::is_insecure_delivery_channel(&qualifier, &number) {
                tracing::warn!(
                    mp_id = mp_id_str,
                    qualifier,
                    address = number,
                    "PARTIN import: dropping a delivery channel that is not an \
                     https:// URL",
                );
                return None;
            }
            Some(CommunicationChannel::new(qualifier, number))
        })
        .collect();

    let (role, sector) = Marktrolle::partin_sender(msg.detect_pruefidentifikator().ok()?.as_u32())?;
    // PARTIN AHB 1.1, ch. 5.1, p. 12: SG1 DTM+157 declares the validity start.
    let mut starts = msg
        .segments()
        .iter()
        .take_while(|s| s.tag != "NAD")
        .filter(|s| s.is("DTM", "157"));
    let valid_from = match starts.next() {
        Some(start) if starts.next().is_none() && start.component_str(0, 2) == Some("303") => Some(
            crate::adapters::parse_dtm_datetime(start.component_str(0, 1)?, Some("303"))?,
        ),
        Some(_) => return None,
        None => None,
    };

    Some(PartnerRecord {
        mp_id: MarktpartnerCode::from(mp_id_str),
        display_name: sender.party_name.as_deref().map(Into::into),
        channels,
        roles: vec![role],
        sector: Some(sector),
        valid_from,
        contacts: vec![],
        country_code: None,
        updated_at: received_at,
    })
}

// ── Handler ───────────────────────────────────────────────────────────────────

/// Accepted EDIFACT `Content-Type` values.
///
/// Per RFC 2838, `application/edifact` is the registered media type for
/// EDIFACT interchanges. `text/plain` is widely used in practice; both are
/// accepted. Any other content-type is rejected with `415 Unsupported Media
/// Type` before the body is read — this limits CPU/memory waste from
/// malformed or hostile requests.
fn is_edifact_content_type(ct: &str) -> bool {
    let base = ct.split(';').next().unwrap_or("").trim();
    matches!(
        base,
        "application/edifact"
            | "text/plain"
            | "application/octet-stream"
            | "text/plain; charset=utf-8"
            | "text/plain; charset=us-ascii"
    )
}

#[utoipa::path(
    post,
    path = "/edifact",
    tag = "edifact",
    request_body(content = String, description = "Raw EDIFACT interchange (UNA+UNB…UNZ)", content_type = "application/edifact"),
    responses(
        (status = 200, description = "Ingest report: at least one message accepted", body = IngestResponse),
        (status = 400, description = "Empty body"),
        (status = 401, description = "Missing or invalid bearer token"),
        (status = 415, description = "Unsupported content type"),
        (status = 422, description = "Ingest report: no message accepted", body = IngestResponse),
        (status = 500, description = "A refusal's dead letter could not be written; resubmit"),
    ),
    security(
        (),
        ("bearer_token" = [])
    )
)]
pub(crate) async fn ingest_edifact(
    State(state): State<Arc<EdifactApiState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let mut unrecorded = None;
    let answer = ingest_report(&state, &headers, &body, &mut unrecorded).await;
    // A refusal whose dead letter could not be written has no record, so the
    // caller is told the request failed and resubmits it.
    if let Some(e) = unrecorded {
        return mako_service::ApiError::internal(
            anyhow::Error::new(e)
                .context("EDIFACT REST ingest: a dead letter could not be written"),
        )
        .into_response();
    }
    match answer {
        Ok(report) => report.into_response(),
        Err(e) => e.into_response(),
    }
}

/// The report answers with the status its own counts decide: `200` while any
/// message was accepted, `422` when none was. A rejected message is still
/// reported message by message, so the body is the report either way.
impl IntoResponse for IngestResponse {
    fn into_response(self) -> axum::response::Response {
        let status = if self.accepted == 0 {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        };
        (status, Json(self)).into_response()
    }
}

/// What the ingest door answers.
enum Answer {
    /// A BDEW interchange's report, answered with the status its counts decide.
    Report(IngestResponse),
    /// A DVGW interchange's report, answered `200` whatever its counts: the
    /// DVGW door states its rejections per message and takes the interchange.
    Dvgw(IngestResponse),
}

impl IntoResponse for Answer {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::Report(r) => r.into_response(),
            Self::Dvgw(r) => Json(r).into_response(),
        }
    }
}

/// Write a dead letter on the REST door, keeping the first failure.
async fn record(
    state: &EdifactApiState,
    reason: &DeadLetterReason,
    unrecorded: &mut Option<mako_engine::error::EngineError>,
) {
    if let Err(e) = state.dl_sink.reject(reason).await
        && unrecorded.is_none()
    {
        *unrecorded = Some(e);
    }
}

async fn ingest_report(
    state: &Arc<EdifactApiState>,
    headers: &axum::http::HeaderMap,
    body: &axum::body::Bytes,
    unrecorded: &mut Option<mako_engine::error::EngineError>,
) -> Result<Answer, mako_service::ApiError> {
    // The ÜZ of every message in the body: arrival-anchored Fristen run from
    // the request, not from when each message reaches its dispatch arm.
    let received_at = state
        .dispatcher
        .as_ref()
        .map_or_else(time::OffsetDateTime::now_utc, |dispatcher| dispatcher.now());
    // Reject non-EDIFACT content types before reading the body.
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_type.is_empty() && !is_edifact_content_type(content_type) {
        return Err(mako_service::ApiError::UnsupportedMediaType(format!(
            "unsupported Content-Type '{content_type}'; \
             expected 'application/edifact' or 'text/plain'"
        )));
    }

    if body.is_empty() {
        return Err(mako_service::ApiError::bad_request(
            "the body is empty; send an EDIFACT interchange",
        ));
    }

    // ── DVGW gas transport ──────────────────────────────────────────────────
    //
    // Tried before the BDEW parse, and nothing above this line may parse the
    // body — a DVGW message rides `ORDERS` or `ORDRSP`, so the BDEW parser
    // accepts an ALOCAT as a well-formed `ORDRSP` *and* reads its
    // Prüfidentifikator correctly out of `RFF+Z13`, which is exactly where it
    // looks. The message therefore routes to the right workflow and arrives as
    // the wrong type: no document code, no gas day, no positions. Neither `UNH`
    // nor the Prüfidentifikator separates the families; only `BGM` DE 1001 does,
    // which is what `try_ingest` sniffs before it commits to the bytes.
    //
    // It returns `None` for a BDEW interchange, so that path pays one head-only
    // scan and nothing else.
    use sha2::Digest as _;
    let receipt = format!("rest:{}", hex::encode(sha2::Sha256::digest(body)));
    let received_at = match &state.dispatcher {
        Some(dispatcher) => dispatcher
            .rest_receipt_time(&receipt, received_at)
            .await
            .map_err(mako_service::ApiError::internal)?,
        None => received_at,
    };
    if let Some(report) =
        crate::dvgw_ingest::try_ingest(state.as_ref(), body, received_at, Some(&receipt)).await
    {
        if let Some(e) = &report.unrecorded
            && unrecorded.is_none()
        {
            *unrecorded = Some(mako_engine::error::EngineError::dead_letter(e.clone()));
        }
        let messages: Vec<MessageResult> = report
            .messages
            .iter()
            .map(|m| MessageResult {
                message_type: m.document.map(|d| d.message_type().to_string()),
                pid: m.pruefidentifikator,
                workflow: m.workflow.clone(),
                // A parsed message carries its document; an error on one is the
                // dispatch failing, not the parse.
                status: if m.error.is_some() && m.document.is_some() {
                    MessageStatus::DispatchFailed
                } else if m.error.is_some() {
                    MessageStatus::ParseError
                } else if m.pruefidentifikator.is_none() {
                    MessageStatus::MissingPid
                } else if m.workflow.is_none() {
                    MessageStatus::UnknownPid
                } else {
                    MessageStatus::Routed
                },
                process_id: m.process_id.clone(),
                // A DVGW message has no MaLo. Its correlation key is the
                // published Zuordnungstupel, which is not a MaLo-shaped value.
                malo_id: None,
                error: m
                    .error
                    .clone()
                    .or_else(|| m.skipped.map(|r| format!("skipped: {r}"))),
            })
            .collect();
        // The CONTRL Empfangsbestätigung is owed here too. CONTRL AHB 1.0 Kap. 2.3.1
        // keys the obligation on Sparte, and the DVGW formats *are* the gas
        // transport layer, so it applies unconditionally — and this handler
        // returns before the BDEW path's own emission block below.
        if let (Some(contrl_svc), Some(header)) =
            (state.contrl_ack.as_deref(), report.header.as_ref())
            && let Err(e) = contrl_svc
                .emit_for_dvgw_interchange(header, &report, received_at, &receipt)
                .await
        {
            record(
                state,
                &DeadLetterReason::ProcessingError {
                    message: format!("contrl_ack_failed: {e}"),
                    context: AuditContext::now()
                        .with_message_type("CONTRL")
                        .with_receiver_eic(header.receiver_id.as_ref())
                        .with_message_ref(header.control_ref.as_ref())
                        .with_tenant_id(state.tenant_id.to_string()),
                },
                unrecorded,
            )
            .await;
        }

        return Ok(Answer::Dvgw(IngestResponse {
            accepted: report.accepted(),
            rejected: report.rejected(),
            messages,
        }));
    }

    let mut messages = Vec::new();
    // Collect successfully-parsed messages for CONTRL Empfangsbestätigung emission
    // after the loop (CONTRL AHB 1.0 Kap. 1.2: one CONTRL per interchange, not per message).
    let mut parsed_msgs: Vec<AnyMessage> = Vec::new();

    // ── Parse interchange (single pass) ──────────────────────────────────────
    //
    // `parse_interchange_full` parses the entire UNB…UNZ envelope in one shot
    // and returns a `ParsedInterchange` with the interchange header and all
    // contained messages.  A single parse is used for three reasons:
    //
    // 1. **Correctness**: `InterchangeHeader::test_indicator` must be checked
    //    *before* dispatching any messages (§AF Kap. 3).  Doing this in a separate
    //    pre-scan parse would double-charge CPU for every production request.
    //
    // 2. **Richer context**: each `MessageEnvelope` carries the interchange
    //    header alongside the message, so the § 147 AO / GoBD `AuditContext` for
    //    `UnknownPid` rejections can include the interchange sender/receiver/ref
    //    instead of synthesising a timestamp-only context.
    //
    // 3. **Structural validation**: `ParsedInterchange::is_structurally_valid()`
    //    checks UNZ message-count and control-ref integrity in one expression.
    let pi = match state.platform.parse_interchange_full(&body[..]) {
        Ok(pi) => pi,
        Err(e) => {
            tracing::warn!(error = %e, "EDIFACT REST ingest: interchange parse error");
            // The same answer the AS4 door gives a file with a syntax error:
            // nothing of it is dispatched, every message is recorded, and the
            // sender is owed a CONTRL Syntaxfehlermeldung.
            let results: Vec<Result<AnyMessage, edi_energy::Error>> = state
                .platform
                .parse_interchange(std::io::Cursor::new(&body[..]))
                .collect();
            if let Err(e) = reject_broken_interchange(
                state,
                state.contrl_ack.as_deref(),
                body,
                &results,
                "edifact-rest",
                received_at,
                &receipt,
            )
            .await
            {
                *unrecorded = Some(e);
            }
            return Ok(Answer::Report(IngestResponse {
                accepted: 0,
                rejected: 1,
                messages: vec![MessageResult {
                    message_type: None,
                    pid: None,
                    workflow: None,
                    status: MessageStatus::ParseError,
                    process_id: None,
                    malo_id: None,
                    error: Some(e.to_string()),
                }],
            }));
        }
    };

    // ── Test-indicator guard (§AF Kap. 3 / Allgemeine Festlegungen V6.1d Kap. 3) ──────
    // DE0035 = "1" means test interchange — must never reach production workflows.
    if pi.header.test_indicator {
        let ctx = AuditContext::from_interchange(
            &pi.header.sender_id,
            &pi.header.receiver_id,
            &pi.header.control_ref,
        )
        .with_tenant_id(state.tenant_id.to_string());
        record(
            state,
            &DeadLetterReason::TestMessage { context: ctx },
            unrecorded,
        )
        .await;
        tracing::warn!(
            sender = %pi.header.sender_id,
            receiver = %pi.header.receiver_id,
            control_ref = %pi.header.control_ref,
            "EDIFACT REST ingest: test interchange (DE0035=1) rejected — \
             must not process test messages on production endpoint (§AF Kap. 3)",
        );
        // `UNB` DE 0035 is a value the production endpoint does not support —
        // `UCI` DE 0085 = 25 „Test-Kennzeichen nicht unterstützt".
        if let Some(contrl_svc) = state.contrl_ack.as_deref()
            && let Err(e) = contrl_svc
                .emit_syntax_error(
                    body,
                    &pi.header,
                    crate::contrl_ack::SyntaxFehler::TestKennzeichen,
                    received_at,
                    &receipt,
                )
                .await
        {
            record(
                state,
                &DeadLetterReason::ProcessingError {
                    message: format!("contrl_syntaxfehler_failed: {e}"),
                    context: AuditContext::from_interchange(
                        &pi.header.sender_id,
                        &pi.header.receiver_id,
                        &pi.header.control_ref,
                    )
                    .with_message_type("CONTRL"),
                },
                unrecorded,
            )
            .await;
        }
        return Ok(Answer::Report(IngestResponse {
            accepted: 0,
            rejected: 1,
            messages: vec![MessageResult {
                message_type: None,
                pid: None,
                workflow: None,
                status: MessageStatus::ParseError,
                process_id: None,
                malo_id: None,
                error: Some(
                    "test interchange rejected (UNB DE0035=1): \
                     test messages must not reach a production endpoint"
                        .to_owned(),
                ),
            }],
        }));
    }

    // The UNB DE0010 recipient MP-ID drives commodity-aware routing of
    // Sparte-split shared PIDs (INSRPT, WiM Gas device processes).
    let recipient_mp_id = pi.header.receiver_id.to_string();
    for (index, env) in pi.messages.into_iter().enumerate() {
        // Partial move: `env.header` remains accessible for AuditContext
        // after `env.message` is moved into `msg`.
        let mut msg = env.message;

        let message_type = msg.try_message_type().map(|t| t.to_string());
        let pid = routing_pid(&msg);
        let workflow = pid
            .and_then(|p| state.resolve_workflow(p.as_u32(), &recipient_mp_id))
            .map(str::to_owned);

        let mut status = MessageStatus::classify(&msg, pid, workflow.as_deref());

        // Conformance is recorded for every routed message, not only the ones
        // whose adapter happens to ask — see `record_ahb_conformance`.
        let conforms = if status == MessageStatus::Routed {
            state.bind_partner_facts(&mut msg, received_at).await;
            record_ahb_conformance(&msg)
        } else {
            false
        };

        // Dead-letter unroutable messages (§ 147 AO / GoBD). A missing PID is
        // dead-lettered on the same path: the message is just as lost, and a
        // silent `accepted: 1` is worse than a rejection because nothing
        // signals it.
        if status.is_unroutable() {
            let ctx = AuditContext::from_interchange(
                &env.header.sender_id,
                &env.header.receiver_id,
                &env.header.control_ref,
            )
            .with_message_type(message_type.as_deref().unwrap_or(""));
            let ctx = if let Some(p) = pid {
                ctx.with_pid(p)
            } else {
                ctx
            };
            let ctx = ctx.with_tenant_id(state.tenant_id.to_string());
            let dead_pid = pid.unwrap_or(mako_engine::ids::Pid::new(1));
            if let Err(e) = record_unroutable(
                state,
                &msg,
                status,
                dead_pid,
                ctx,
                received_at,
                &format!("{receipt}:{index}"),
            )
            .await
                && unrecorded.is_none()
            {
                *unrecorded = Some(e);
            }
        }

        if conforms {
            state
                .store_partin(&msg, &env.header.sender_id, received_at)
                .await;
        }

        // Phase 2: execute workflow command if dispatcher is wired.
        let mut dispatch_process_id: Option<String> = None;
        let mut dispatch_malo_id: Option<String> = None;
        let mut dispatch_error: Option<String> = None;
        if let (Some(pid_val), Some(wf_name), Some(dispatcher)) =
            (pid, workflow.as_deref(), state.dispatcher.as_deref())
            && matches!(status, MessageStatus::Routed)
        {
            match dispatcher
                .dispatch_with_receipt(
                    &msg,
                    wf_name,
                    pid_val.as_u32(),
                    received_at,
                    Some(crate::ingest_dispatcher::IngestReceipt::Rest(&format!(
                        "{receipt}:{index}"
                    ))),
                )
                .await
            {
                Ok(outcome) => {
                    use crate::ingest_dispatcher::IngestOutcome;
                    match &outcome {
                        IngestOutcome::Spawned { process_id, .. }
                        | IngestOutcome::Dispatched { process_id, .. } => {
                            dispatch_process_id = Some(process_id.to_string());
                        }
                        IngestOutcome::Skipped { .. } => {}
                    }
                    // The router resolved this PID, so the interchange was
                    // accepted — but no arm consumed it. An acknowledged
                    // inbound message with no process behind it is exactly the
                    // trace § 147 AO / GoBD require, so it is recorded rather
                    // than only logged.
                    if let Some((wf, reason)) = outcome.coverage_gap() {
                        record(
                            state,
                            &DeadLetterReason::NotDispatchable {
                                workflow_name: wf.to_owned(),
                                reason: reason.to_owned(),
                                context: AuditContext::from_interchange(
                                    &env.header.sender_id,
                                    &env.header.receiver_id,
                                    &env.header.control_ref,
                                )
                                .with_message_type(message_type.as_deref().unwrap_or(""))
                                .with_pid(pid_val)
                                .with_tenant_id(state.tenant_id.to_string()),
                            },
                            unrecorded,
                        )
                        .await;
                    }
                    // Extract MaLo from the raw message for the response.
                    dispatch_malo_id = Some(String::from(
                        crate::ingest_dispatcher::extract_malo_from_msg(&msg),
                    ))
                    .filter(|s| !s.is_empty());
                    tracing::debug!(
                        workflow    = %wf_name,
                        pid         = pid_val.as_u32(),
                        outcome     = ?outcome,
                        process_id  = ?dispatch_process_id,
                        malo_id     = ?dispatch_malo_id,
                        "EDIFACT REST ingest: Phase 2 command dispatched",
                    );
                }
                Err(e) => {
                    if let Err(dl) = dead_letter_dispatch_failure(
                        state.dl_sink.as_ref(),
                        AuditContext::from_interchange(
                            &env.header.sender_id,
                            &env.header.receiver_id,
                            &env.header.control_ref,
                        )
                        .with_message_type(message_type.as_deref().unwrap_or(""))
                        .with_pid(pid_val)
                        .with_tenant_id(state.tenant_id.to_string()),
                        wf_name,
                        &e,
                    )
                    .await
                        && unrecorded.is_none()
                    {
                        *unrecorded = Some(dl);
                    }
                    tracing::error!(
                        workflow = %wf_name,
                        pid      = pid_val.as_u32(),
                        error    = %e,
                        "EDIFACT REST ingest: Phase 2 command dispatch failed — dead-lettered",
                    );
                    status = MessageStatus::DispatchFailed;
                    dispatch_error = Some(format!("dispatch failed: {e}"));
                }
            }
        }

        messages.push(MessageResult {
            message_type,
            pid: pid.map(|p| p.as_u32()),
            workflow,
            status,
            process_id: dispatch_process_id,
            malo_id: dispatch_malo_id,
            error: dispatch_error,
        });
        parsed_msgs.push(msg);
    }

    // Emit CONTRL Empfangsbestätigung for Gas interchanges (CONTRL AHB 1.0 Kap. 1.2).
    // One CONTRL per interchange (not per message) — emitted once after all messages
    // from the UNB…UNZ have been collected.
    if let Some(contrl_svc) = state.contrl_ack.as_deref() {
        let refs: Vec<&AnyMessage> = parsed_msgs.iter().collect();
        if let Err(e) = contrl_svc
            .emit_for_interchange(&refs, Some(&pi.header), received_at, &receipt)
            .await
        {
            record(
                state,
                &DeadLetterReason::ProcessingError {
                    message: format!("contrl_ack_failed: {e}"),
                    context: AuditContext::from_interchange(
                        &pi.header.sender_id,
                        &pi.header.receiver_id,
                        &pi.header.control_ref,
                    )
                    .with_message_type("CONTRL"),
                },
                unrecorded,
            )
            .await;
        }
    }

    let accepted = messages.iter().filter(|m| !m.status.is_rejected()).count();
    let rejected = messages.len() - accepted;

    Ok(Answer::Report(IngestResponse {
        accepted,
        rejected,
        messages,
    }))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// Whether a DVGW interchange carried a GABi-Gas ALOCAT.
///
/// CONTRL AHB 1.0 Kap. 2.3.1 shortens that interchange's CONTRL window to 45
/// minutes; every other DVGW format keeps the 6 hours.
#[cfg(test)]
mod classify_tests {
    use super::MessageStatus;
    use edi_energy::AnyMessage;

    const LF: &str = "9900204000002";
    const NB: &str = "9900357000004";

    /// A GPKE Anmeldung, with `NAD+MS` / `NAD+MR` under the caller's control.
    fn utilmd(nad: &str) -> AnyMessage {
        let wire = format!(
            "UNB+UNOC:3+{LF}:500+{NB}:500+260804:1045+R1'\
UNH+1+UTILMD:D:11A:UN:S2.1'BGM+E01+55001+9'DTM+137:202608041045?+00:303'\
{nad}UNT+6+1'UNZ+1+R1'"
        );
        edi_energy::parse(wire.as_bytes()).expect("the fixture parses")
    }

    fn pid() -> Option<mako_engine::ids::Pid> {
        mako_engine::ids::Pid::from_u32(55001)
    }

    /// The control: with both parties present the message routes.
    #[test]
    fn partin_records_the_declared_validity_start_and_refuses_ambiguous_evidence() {
        let wire = include_str!(
            "../../../../crates/edi-energy/tests/fixtures/partin/valid/pid_37001_1_0f.edi"
        );
        let at = time::macros::datetime!(2026-10-01 00:00 UTC);
        let read = |dtm: &str| {
            let input = wire.replace("NAD+MS", &format!("{dtm}NAD+MS"));
            let AnyMessage::Partin(msg) = edi_energy::parse(input.as_bytes()).unwrap() else {
                panic!("PARTIN")
            };
            super::partin_to_partner_record(&msg, at)
        };
        assert_eq!(read("").unwrap().valid_from, None);
        let start = "DTM+157:202611010100?+01:303'";
        let record = read(start).unwrap();
        assert_eq!(
            record.valid_from,
            Some(time::macros::datetime!(2026-11-01 00:00 UTC))
        );
        assert_eq!(record.updated_at, at);
        assert!(read(&start.repeat(2)).is_none());
        assert!(read("DTM+157:20261101:102'").is_none());
    }

    #[test]
    fn a_message_carrying_both_parties_is_routed() {
        let msg = utilmd(&format!("NAD+MS+{LF}::293'NAD+MR+{NB}::293'"));
        assert_eq!(
            MessageStatus::classify(&msg, pid(), Some("gpke-lf-anmeldung")),
            MessageStatus::Routed
        );
        assert_eq!(MessageStatus::missing_party(&msg), None);
    }

    /// # Why this is a test
    ///
    /// Every adapter reads the sender as
    /// `sender().and_then(|n| n.party_id.as_deref()).unwrap_or("")` — 47 sites.
    /// That empty string becomes the workflow's counterparty, and the
    /// counterparty is what the answer's outbox entry is addressed to. A
    /// message with no `NAD+MS` admitted at ingest would spawn a real process,
    /// run a real Frist, and produce an answer addressed to nobody — surfacing
    /// much later as an `OutboxExhausted` dead letter for partner `""` rather
    /// than as the defective message it is.
    #[test]
    fn a_message_without_a_sender_party_is_refused() {
        let msg = utilmd(&format!("NAD+MR+{NB}::293'"));
        assert_eq!(MessageStatus::missing_party(&msg), Some("MS"));
        assert_eq!(
            MessageStatus::classify(&msg, pid(), Some("gpke-lf-anmeldung")),
            MessageStatus::MissingParty
        );
        assert!(MessageStatus::MissingParty.is_unroutable());
    }

    /// `NAD+MR` decides which of the operator's own MP-IDs was addressed, and
    /// therefore the Sparte and the Marktrolle. Without it every Gas message
    /// silently reads as Strom and is answered out of the wrong
    /// Entscheidungsbaum.
    #[test]
    fn a_message_without_a_receiver_party_is_refused() {
        let msg = utilmd(&format!("NAD+MS+{LF}::293'"));
        assert_eq!(MessageStatus::missing_party(&msg), Some("MR"));
        assert_eq!(
            MessageStatus::classify(&msg, pid(), Some("gpke-lf-anmeldung")),
            MessageStatus::MissingParty
        );
    }

    /// `makod_validation_failed_total` has exactly one emitter, and it is the
    /// boundary recorder.
    ///
    /// # Why this is a test
    ///
    /// The metric carries `message_type` and `release`, and only the boundary
    /// knows both. Emitting it from the AS4 parse-error branch would hard-code
    /// the pair and count no AHB validation failure at all; emitting it from
    /// the adapters would count adapter invocations rather than messages, and
    /// report nothing for the 30 registries that never validate. One emitter,
    /// at the boundary, is the only shape that counts each inbound message
    /// once.
    #[test]
    fn the_conformance_counter_has_one_emitter() {
        const SOURCES: &[(&str, &str)] = &[
            ("edifact_api.rs", include_str!("edifact_api.rs")),
            ("as4_ingest.rs", include_str!("../transport/as4_ingest.rs")),
            (
                "adapters/mod.rs",
                include_str!("../orchestrator/adapters/mod.rs"),
            ),
            (
                "adapters/gpke.rs",
                include_str!("../orchestrator/adapters/gpke.rs"),
            ),
            (
                "adapters/wim.rs",
                include_str!("../orchestrator/adapters/wim.rs"),
            ),
            (
                "adapters/geli_gas.rs",
                include_str!("../orchestrator/adapters/geli_gas.rs"),
            ),
            (
                "adapters/gabi_gas.rs",
                include_str!("../orchestrator/adapters/gabi_gas.rs"),
            ),
            (
                "adapters/mabis.rs",
                include_str!("../orchestrator/adapters/mabis.rs"),
            ),
        ];
        // Split so the needle does not appear verbatim in this file, which is
        // one of the sources being scanned.
        let needle = concat!(".validation", "_failed(");
        for (file, src) in SOURCES {
            let calls = src.matches(needle).count();
            let expected = usize::from(*file == "edifact_api.rs");
            assert_eq!(
                calls, expected,
                "{file} emits makod_validation_failed_total {calls} time(s), expected \
                 {expected}. The single emitter is record_ahb_conformance."
            );
        }
    }

    /// An APERAK is a Quittung, not a Geschäftsvorfall: the APERAK AHB 1.1
    /// tabulates it by Ausprägung (Fehlermeldung / Anerkennungsmeldung, Kap. 3, S. 26)
    /// and publishes no Prüfidentifikator for it. Its `BGM` DE 1004 is a
    /// Dokumentennummer, and one that reads as `29001` must not route it to the
    /// COMDIS „Ablehnung REMADV" owner — it would fail there as „expected
    /// COMDIS" and be dead-lettered.
    #[test]
    fn an_aperak_is_never_routed_by_its_document_number() {
        let wire = include_bytes!(
            "../../../../crates/edi-energy/tests/fixtures/aperak/valid/beispiel_29001_verarbeitbarkeitsfehler.edi"
        );
        let msg = edi_energy::parse(wire).expect("the APERAK fixture parses");
        assert_eq!(
            super::routing_pid(&msg),
            None,
            "an APERAK carries no Prüfidentifikator"
        );
        assert_eq!(
            MessageStatus::classify(&msg, super::routing_pid(&msg), None),
            MessageStatus::NoPid
        );
    }

    /// CONTRL is a UN/EDIFACT service message, not an EDI@Energy business one:
    /// it carries no `NAD` and no Prüfidentifikator by construction, so the
    /// party rule must not turn every acknowledgement into a dead letter.
    #[test]
    fn a_contrl_is_exempt_from_both_rules() {
        let wire = format!(
            "UNB+UNOC:3+{NB}:500+{LF}:500+260804:1045+R2'\
UNH+1+CONTRL:D:3:UN:2.0b'UCI+R1+{NB}:500+{LF}:500+7'UNT+3+1'UNZ+1+R2'"
        );
        let msg = edi_energy::parse(wire.as_bytes()).expect("the CONTRL fixture parses");
        assert_eq!(
            MessageStatus::classify(&msg, None, None),
            MessageStatus::NoPid
        );
        assert!(!MessageStatus::NoPid.is_unroutable());
    }
}
