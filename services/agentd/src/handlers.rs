//! HTTP handlers — CloudEvent ingest, runs a person starts, and inventory.
//!
//! ## Two doors, both admit and return
//!
//! `POST /webhook` (an event) and `POST /api/v1/runs` (a person) **admit and
//! return**: the policy gate, the quota reservation, the case binding and the
//! claim on the admission key all commit inside the transaction that writes the
//! run's first record, and only then does the door answer `202` with the run
//! ids. So a `202` means *this will be acted on*; the run's state, steps and
//! result are read at `/api/v1/oversight/runs/{run}`.
//!
//! ## Human doors are authorized, not just authenticated
//!
//! `POST /api/v1/runs`, `POST /api/v1/erasure` and the two inventory reads ask the **same Cedar set** the
//! runtime checks every effect against, under agentd's own `api:` verbs. A
//! `Claims` extractor on its own proves the realm knows the caller and says
//! nothing about whether they may spend a run on a Marktlokation, so each of
//! those handlers begins with a `refusal` check and a `403` that names the
//! verb. `POST /webhook` is the machine door and is authenticated by the
//! Standard Webhooks signature instead.
//!
//! Nothing is here that agentplane's operator surface already answers. The
//! worklist, run views, case history and event delivery are its own, mounted by
//! [`plane::oversight`] under `/api/v1/oversight`: re-implementing them would put
//! a second copy of an authorization rule in this file, and the copy that drifts
//! is the one people read.
//!
//! The same argument is why there is no in-memory decision log here. It would be
//! a second copy of a fact the journal owns, and the weaker one: lost on a
//! restart, and holding only what *this instance* handled on a service whose
//! Postgres backend exists for several sharing one store.
//!
//! [`plane::oversight`]: crate::plane::oversight

use crate::plane::{Accepted, Envelope, EraseError, Plane, Reception};
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use mako_service::oidc::Claims;
use mako_service::{ApiError, ApiResult, Json};
use secrecy::ExposeSecret;
use serde_json::Value;

use crate::config::{AgentdConfig, Secrets};

// ── AppState ──────────────────────────────────────────────────────────────────

/// Shared application state injected into all handlers via `axum::extract::State`.
pub struct AppState {
    pub cfg: Arc<AgentdConfig>,
    /// The same credentials with their `env:VAR` indirection resolved. The
    /// config keeps the placeholders; comparing an HMAC against one of those
    /// would reject every legitimate webhook.
    pub secrets: Secrets,
    /// The agentplane runtime and its routing table.
    ///
    /// Replaces the orchestrator, registry, session loop, MCP pool and
    /// dead-letter queue: routing is the only part agentplane does not do, and
    /// a failed run resumes from its journal rather than landing in a queue.
    ///
    /// Back-pressure lives with it rather than here: `[quota]
    /// max_concurrent_runs` is reserved in the store at admission, so it holds
    /// across instances and counts *runs* rather than one permit for a fan-out
    /// that starts six of them.
    pub plane: Plane,
    /// The same compiled Cedar set the runtime checks every effect against.
    ///
    /// Held here so agentd's **own** doors are authorized by the policy the
    /// deployment reviewed, rather than by the fact that a caller had a token.
    /// One engine, not two: a second policy source for the REST surface is a
    /// second place for an audience to drift from the one the worklist uses.
    pub policy: Arc<dyn agentplane::core::PolicyEngine>,
}

/// The refusal a caller the policy set does not admit gets, or `None` when they
/// are admitted.
///
/// `Option` rather than `Result`: "no refusal" reads more honestly than
/// "Ok(())" for a check whose only product is the refusal itself. The `403`
/// body names the verb, so an operator reading it can ask for the role rather
/// than guessing which door refused them. The roles come from the verified
/// token; nothing in the request body reaches this.
fn refusal(state: &AppState, claims: &Claims, action: &'static str) -> Option<ApiError> {
    if crate::plane::policy::caller_may(
        state.policy.as_ref(),
        claims.sub(),
        &claims.0.mako_roles,
        claims.tenant(),
        action,
    ) {
        return None;
    }
    tracing::warn!(
        sub = claims.sub(),
        action,
        "agentd: caller is authenticated but not authorized for this action"
    );
    Some(ApiError::forbidden(format!(
        "your roles do not admit `{action}` on this plane — authorization comes from the \
         Cedar set in agentd's policy, not from holding a token"
    )))
}

/// The three CloudEvents attributes this door cannot work without.
///
/// Refused rather than defaulted. `id` and `source` are the identity a
/// redelivery keeps and therefore the admission key: an unset attribute arrives
/// as `""`, which is a perfectly good key, so one message would claim it and
/// every later one — from any emitter — would be answered with that message's
/// run. `type` is what the router matches on, and a placeholder matches
/// nothing, which is answered `204` and reads exactly like "nobody subscribes".
fn identify(event: &Value) -> Result<(&str, &str, &str), &'static str> {
    let attribute = |name: &'static str| -> Result<&str, &'static str> {
        match event[name].as_str() {
            Some(v) if !v.trim().is_empty() => Ok(v),
            _ => Err(name),
        }
    };
    Ok((attribute("id")?, attribute("source")?, attribute("type")?))
}

pub async fn webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let event = match mako_service::webhook::verify_cloud_event(
        &state.cfg.tenant,
        state
            .secrets
            .inbound_hmac_secret
            .as_ref()
            .map(|s| s.expose_secret()),
        &headers,
        &body,
    ) {
        Ok(event) => event,
        Err(err) => return err.into_response(),
    };

    // Identity first, and refused rather than defaulted — see `identify`.
    let (event_id, event_source, event_type) = match identify(&event) {
        Ok(triple) => triple,
        Err(missing) => {
            tracing::warn!(
                attribute = missing,
                "agentd: CloudEvent is missing a required attribute — refused"
            );
            return ApiError::bad_request(format!("CloudEvent carries no {missing} attribute"))
                .into_response();
        }
    };
    let (event_id, event_source, event_type) = (
        event_id.to_owned(),
        event_source.to_owned(),
        event_type.to_owned(),
    );
    let data = event["data"].clone();

    // There is deliberately no duplicate check here: deduplication happens where
    // the run is admitted, so it holds across instances and across a restart
    // rather than in this process's memory. See `Envelope::admission_key`.
    //
    // The routing table is therefore the only admission filter. A second
    // event-type list in config that nothing reconciles with the manifests mutes
    // a specialist behind a 204 that reads exactly like "nobody subscribes".
    if !state.plane.router().accepts(&event_type) {
        tracing::debug!(event_type, "agentd: no specialist subscribes to this event");
        return StatusCode::NO_CONTENT.into_response();
    }

    tracing::info!(event_type, event_id, "agentd: trigger received");

    // ── Admit, durably, before anything is acknowledged ──────────────────
    //
    // The emitter advances its outbox cursor on the 2xx, so an acknowledgement
    // that returns before anything durable is written is a promise about nothing:
    // a process that stops before the admission key is claimed — a deploy, a
    // SIGTERM, a crash — loses the event with no record that it arrived.
    //
    // `Plane::accept` returns once admission has committed. The *work* continues
    // in the background and is durable by its own mechanism: the run holds a
    // lease, and a lease that lapses without release is taken over and resumed by
    // the sweeper's recovery pass.
    let envelope = Envelope {
        id: &event_id,
        source: &event_source,
        event_type: &event_type,
    };
    let accepted = state.plane.accept(envelope, data).await;

    admission_response(&event_id, &event_type, &accepted)
}

/// The answer to an admission — `202` with the run ids, or why not.
///
/// The status code is a retry instruction. mako's own emitter treats **429 and
/// 5xx as transient and every other 4xx as permanent** (`post_ce_with_retry`),
/// so the code chosen here decides whether a message is resent or
/// dead-lettered — and both mistakes cost. A permanent refusal answered `429`
/// burns the retry schedule and lands in the dead-letter list anyway, five
/// attempts later; a transient one answered `422` is dead-lettered at once, on
/// a market message. A person starting a run reads the same codes.
///
/// Partial success is success: a retry is answered with the runs already
/// holding those keys, so nothing is duplicated and nothing is lost.
fn admission_response(event_id: &str, event_type: &str, accepted: &[Accepted]) -> Response {
    match Plane::reception(accepted) {
        Reception::Admitted => {
            // The run ids, in the body. A bare `202` tells a caller the message
            // was taken and gives them nothing to follow; these are the journal
            // keys `/api/v1/oversight/runs/{id}` takes.
            (StatusCode::ACCEPTED, Json(accepted)).into_response()
        }
        Reception::Retry => {
            tracing::warn!(
                event_id,
                event_type,
                specialists = accepted.len(),
                "agentd: no specialist could be admitted — asking the emitter to resend"
            );
            ApiError::too_many_requests(
                "no specialist could be admitted now; resend the event — the runs already \
                 admitted under its keys are answered again, not duplicated",
            )
            .with_fields(serde_json::json!({ "admissions": accepted }))
            .into_response()
        }
        Reception::Unprocessable => {
            // Loud, because this one does not come back. The message is going
            // to the emitter's dead-letter list now, which is where an operator
            // will see it — and that is the point: a payload no subscribing
            // specialist can act on should surface today, not after a retry
            // schedule that was never going to change the answer.
            tracing::error!(
                event_id,
                event_type,
                specialists = accepted.len(),
                "agentd: no specialist can act on this event and resending cannot help — \
                 it will be dead-lettered by the emitter"
            );
            ApiError::unprocessable_with(
                "no specialist subscribing to this event can act on it, and resending cannot \
                 help",
                serde_json::json!({ "admissions": accepted }),
            )
            .into_response()
        }
    }
}

/// What a person asks a run for. Every field is named: an unknown one is a
/// `422`, because a misspelt `agent` read as absent would start every
/// subscribing specialist instead of the one named.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    /// The specialist to run; absent, every one subscribed to `event_type`.
    pub agent: Option<String>,
    /// The event type the run answers (`manual` when absent).
    pub event_type: Option<String>,
    /// The event's data, handed to the specialist as is.
    #[serde(default)]
    pub input: Value,
}

#[utoipa::path(
    post,
    path = "/api/v1/runs",
    tag = "runs",
    params(("Idempotency-Key" = Option<String>, Header, description = "A retried request with the same key is answered with the runs it already admitted")),
    request_body = RunRequest,
    responses(
        (status = 202, description = "The runs admitted, each with its journal key", body = serde_json::Value),
        (status = 403, description = "Cedar `api:run.start` refused", body = ApiError),
        (status = 404, description = "No activated specialist has that name", body = ApiError),
        (status = 422, description = "No subscribing specialist can act on the request", body = ApiError),
        (status = 429, description = "No specialist could be admitted now; resend", body = ApiError),
    ),
)]
pub async fn start_runs(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    headers: HeaderMap,
    Json(req): Json<RunRequest>,
) -> impl IntoResponse {
    // Authenticated *and* authorized. Without the second half every principal
    // the realm issues a token to could start any specialist on any
    // Marktlokation and spend the tenant's model budget doing it.
    if let Some(refused) = refusal(&state, &claims, crate::plane::policy::action::RUN_START) {
        return refused.into_response();
    }

    // No concurrency cap here. It was an in-process semaphore, and the ceiling
    // that replaced it is `[quota] max_concurrent_runs` — reserved in the store
    // at admission, so it holds across instances and a refusal names the tenant
    // that reached it rather than the process that happened to receive the
    // request.
    let agent_name = req.agent;
    let event_type = req.event_type.unwrap_or_else(|| "manual".to_owned());
    let data = req.input;

    // A named agent that does not exist is a 404, not an empty list: `200 OK []`
    // is byte-identical to "the specialists ran and had nothing to say".
    if let Some(name) = agent_name.as_deref()
        && !state.plane.router().routes().iter().any(|r| r.name == name)
    {
        tracing::debug!(
            agent = name,
            "agentd: no specialist of that name is activated — GET /api/v1/agents lists the ones \
             that are"
        );
        return ApiError::NotFound.into_response();
    }

    if agent_name.as_deref() == Some("billing-anomaly-agent") && !invoice_explanation_input(&data) {
        return ApiError::unprocessable(
            "Provide record_id and optionally a positive position_number",
        )
        .with_code("invalid_invoice_explanation")
        .into_response();
    }

    // The webhook's at-most-once admission, offered rather than imposed: with an
    // `Idempotency-Key` a retried POST is answered with the run it already
    // started; without one, every request is its own event.
    let event_id = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    // The plane itself is the producer here, which keeps a manual run's key out
    // of every bus emitter's namespace.
    let event_source = mako_service::source("agentd", &state.cfg.tenant);
    tracing::info!(
        event_type,
        event_id,
        ?agent_name,
        "agentd: run started by a person"
    );

    let envelope = Envelope {
        id: &event_id,
        source: &event_source,
        event_type: &event_type,
    };

    // Admitted, not awaited: the runs are journaled and leased like a
    // webhook's, and their state, steps and result are read where every run's
    // are — `/api/v1/oversight/runs/{run}`. A request held open for a model's
    // answer is a request a proxy, a browser or a person gives up on.
    // Journaled as each run's starter, who alone follows and stops it at
    // `/api/v1/runs/{run}/schritte` and `/stopp`.
    let starter = claims.sub();
    let accepted = match agent_name.as_deref() {
        Some(name) => state
            .plane
            .accept_named_by(name, envelope, data, starter)
            .await
            .into_iter()
            .collect(),
        None => state.plane.accept_by(envelope, data, starter).await,
    };
    if accepted.is_empty() {
        return ApiError::unprocessable(format!(
            "no specialist subscribes to `{event_type}` — name one with `agent`"
        ))
        .into_response();
    }
    admission_response(&event_id, &event_type, &accepted)
}

fn invoice_explanation_input(input: &Value) -> bool {
    input.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| matches!(key.as_str(), "record_id" | "position_number"))
            && fields
                .get("record_id")
                .and_then(Value::as_str)
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
            && fields.get("position_number").is_none_or(|value| {
                value
                    .as_u64()
                    .is_some_and(|n| (1..=u64::from(u32::MAX)).contains(&n))
            })
    })
}

/// `GET /api/v1/hinweise` — the open worklist rows the caller's roles may
/// answer, each filed under its Anker: the Desk's Hinweise. Read under the
/// verb the oversight worklist is.
#[utoipa::path(
    get,
    path = "/api/v1/hinweise",
    tag = "desk",
    responses(
        (status = 200, description = "The open worklist rows the caller's roles may answer, each under its Anker", body = serde_json::Value),
        (status = 403, description = "Cedar `api:task.list` refused", body = ApiError),
    ),
)]
pub async fn hinweise(
    State(state): State<Arc<AppState>>,
    claims: Claims,
) -> ApiResult<Json<Vec<crate::plane::Hinweis>>> {
    if let Some(refused) = refusal(&state, &claims, agentplane::api::action::TASK_LIST) {
        return Err(refused);
    }
    state
        .plane
        .hinweise(&claims.principal().roles)
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("read the worklist: {e}")))
}

/// `GET /api/v1/runs/{run}/antwort` — a run's answer, sentence by sentence,
/// each with the call it cites and whether that call's output carries its
/// figures. Read under the verb the oversight run view is (`RUN_READ`); a run
/// a person started is read only by that person, a run nobody started by
/// anyone holding the verb.
#[utoipa::path(
    get,
    path = "/api/v1/runs/{run}/antwort",
    tag = "runs",
    params(("run" = String, Path, description = "The run id the admission answered")),
    responses(
        (status = 200, description = "The run's answer, sentence by sentence, each with the call it cites", body = serde_json::Value),
        (status = 403, description = "Cedar `api:run.read` refused, or the run is another person's", body = ApiError),
        (status = 404, description = "No such run", body = ApiError),
    ),
)]
pub async fn answer(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    axum::extract::Path(run): axum::extract::Path<String>,
) -> ApiResult<Json<crate::plane::Answer>> {
    if let Some(refused) = refusal(&state, &claims, agentplane::api::action::RUN_READ) {
        return Err(refused);
    }
    zugriff(&state, &claims, &run, Zugriff::Lesen).await?;
    match state.plane.answer(&run, &claims.principal().sub).await {
        Ok(Some(answer)) => Ok(Json(answer)),
        Ok(None) => Err(ApiError::NotFound),
        Err(e) => Err(ApiError::internal(anyhow::anyhow!(
            "read the answer of run {run}: {e}"
        ))),
    }
}

/// How often a follower re-reads the journal when no append wakes it first —
/// agentplane's A2A stream's interval.
const SCHRITTE_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// The comment sent on an idle stream, so an intermediary does not reap a
/// run that is waiting on a model.
const SCHRITTE_KEEP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);

/// Who may act on a run, beside the verb its route asks.
#[derive(Clone, Copy)]
enum Zugriff {
    /// Read its answer or follow it: a run a person started is theirs alone;
    /// a run nobody started — an event's, a waiting proposal's — is the
    /// tenant's, under the verb.
    Lesen,
    /// Stop it here: only a run's starter. A run nobody started is stopped on
    /// the oversight surface (`RUN_CANCEL`).
    Stoppen,
}

/// The run-level half of who may read or stop `run`; the verb is checked
/// before. A run reads its Anker under its starter's roles, so a person's run
/// is nobody else's to read here — the oversight surface is where an operator
/// reads anyone's run, under its own verbs.
async fn zugriff(
    state: &AppState,
    claims: &Claims,
    run: &str,
    zugriff: Zugriff,
) -> Result<(), ApiError> {
    let not_the_starter = |detail: &str| ApiError::forbidden(detail).with_code("not_the_starter");
    match (state.plane.starter(run).await, zugriff) {
        (Ok(None), _) => Err(ApiError::NotFound),
        (Ok(Some(Some(starter))), _) if starter == claims.sub() => Ok(()),
        (Ok(Some(None)), Zugriff::Lesen) => Ok(()),
        (Ok(Some(Some(_))), _) => Err(not_the_starter(
            "only the person who started this run reads, follows or stops it here; anyone \
             else reads and stops runs on the oversight surface",
        )),
        (Ok(Some(None)), Zugriff::Stoppen) => Err(not_the_starter(
            "nobody started this run by hand, so it is stopped on the oversight surface, not \
             here",
        )),
        (Err(e), _) => Err(ApiError::internal(anyhow::anyhow!(
            "read who started run {run}: {e}"
        ))),
    }
}

/// `GET /api/v1/runs/{run}/schritte` — the run's reads as they are journaled,
/// as Server-Sent Events, then its conclusion.
///
/// `schritt` per settled tool call, then `antwort` — the [`Answer`] `GET
/// …/antwort` returns for the run, unchanged — or `abgebrochen` with who
/// stopped it, after which the stream ends. Each event's `id` is the journal
/// sequence of the record it is derived from, and a reconnect's
/// `Last-Event-ID` continues after it, so no step is missed or repeated.
///
/// Read from the journal, never from an in-process channel — woken by the
/// store's append hint, with a poll as the fallback — so any instance serves
/// it and it cannot disagree with history (agentplane `api::a2a_stream`).
/// Authorized exactly as the answer read is: `RUN_READ`, and a run a person
/// started only for that person.
///
/// [`Answer`]: crate::plane::Answer
#[utoipa::path(
    get,
    path = "/api/v1/runs/{run}/schritte",
    tag = "runs",
    params(
        ("run" = String, Path, description = "The run id the admission answered"),
        ("Last-Event-ID" = Option<String>, Header, description = "Continue after this journal sequence"),
    ),
    responses(
        (status = 200, description = "Server-Sent Events: `schritt` per settled tool call, then `antwort` or `abgebrochen`", content_type = "text/event-stream", body = String),
        (status = 403, description = "Cedar `api:run.read` refused, or the run is another person's", body = ApiError),
        (status = 404, description = "No such run", body = ApiError),
        (status = 422, description = "`Last-Event-ID` repeated or not an id this stream sent", body = ApiError),
    ),
)]
pub async fn schritte(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    headers: HeaderMap,
    axum::extract::Path(run): axum::extract::Path<String>,
) -> ApiResult<Response> {
    use axum::response::sse::{KeepAlive, Sse};
    if let Some(refused) = refusal(&state, &claims, agentplane::api::action::RUN_READ) {
        return Err(refused);
    }
    let nach = match mako_service::headers::single_str(&headers, "last-event-id") {
        Err(_) => {
            return Err(ApiError::unprocessable(
                "`Last-Event-ID` arrived more than once",
            ));
        }
        Ok(None) => 0,
        Ok(Some(raw)) => raw.trim().parse::<u64>().map_err(|_| {
            ApiError::unprocessable("`Last-Event-ID` is not an event id this stream sent")
        })?,
    };
    zugriff(&state, &claims, &run, Zugriff::Lesen).await?;
    let id = agentplane::core::RunId::parse(&run).map_err(|_| ApiError::NotFound)?;
    let folge = Folge {
        state,
        run: id,
        reader: claims.sub().to_owned(),
        nach,
        next: 0,
        faltung: crate::plane::schritte::Faltung::default(),
        pending: std::collections::VecDeque::new(),
        watch: None,
        watching: false,
        ended: false,
    };
    let stream = futures_util::stream::unfold(folge, Folge::next_event);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(SCHRITTE_KEEP_ALIVE))
        .into_response())
}

/// The state behind one `schritte` stream.
struct Folge {
    state: Arc<AppState>,
    run: agentplane::core::RunId,
    reader: String,
    /// The last event id the subscriber holds; only later ones are sent.
    nach: u64,
    /// The next journal sequence to read.
    next: u64,
    faltung: crate::plane::schritte::Faltung,
    pending: std::collections::VecDeque<axum::response::sse::Event>,
    watch: Option<agentplane::journal::AppendWatch>,
    watching: bool,
    ended: bool,
}

impl Folge {
    async fn next_event(
        mut self,
    ) -> Option<(
        Result<axum::response::sse::Event, std::convert::Infallible>,
        Self,
    )> {
        use crate::plane::schritte::Gefaltet;
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some((Ok(event), self));
            }
            if self.ended {
                return None;
            }
            let runtime = self.state.plane.runtime();
            // Subscribed before the first read, so an append between the two
            // still wakes the loop.
            if !self.watching {
                self.watch = runtime.journal().watch(self.run).await;
                self.watching = true;
            }
            // A read that fails is not a run that failed: the stream ends, and
            // a reconnect is told the truth from the journal.
            let records = runtime.journal().read(self.run, self.next).await.ok()?;
            let um = crate::plane::schritte::jetzt();
            for record in &records {
                self.next = record.seq() + 1;
                match self.faltung.falte(record, &um) {
                    Some(Gefaltet::Schritt(schritt)) if schritt.seq > self.nach => {
                        let seq = schritt.seq;
                        self.pending.push_back(sse("schritt", seq, &schritt));
                    }
                    Some(Gefaltet::Ende { seq, abgebrochen }) => {
                        self.ended = true;
                        if seq <= self.nach {
                            break;
                        }
                        match abgebrochen {
                            Some(a) => self.pending.push_back(sse("abgebrochen", seq, &a)),
                            None => {
                                let answer = self
                                    .state
                                    .plane
                                    .answer(&self.run.to_string(), &self.reader)
                                    .await
                                    .ok()
                                    .flatten()?;
                                self.pending.push_back(sse("antwort", seq, &answer));
                            }
                        }
                        break;
                    }
                    _ => {}
                }
            }
            if !self.pending.is_empty() || self.ended {
                continue;
            }
            // A stream to a run that waits for days would hold a graceful
            // shutdown open; ending is safe because a reconnect resumes from
            // the journal.
            if runtime.is_draining() {
                return None;
            }
            match self.watch.as_mut() {
                Some(watch) => {
                    if let Ok(None) = tokio::time::timeout(SCHRITTE_POLL, watch.changed()).await {
                        self.watch = None;
                    }
                }
                None => tokio::time::sleep(SCHRITTE_POLL).await,
            }
        }
    }
}

/// One named event with the journal sequence as its id.
fn sse(name: &str, seq: u64, data: &impl serde::Serialize) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(name)
        .id(seq.to_string())
        .data(serde_json::to_string(data).unwrap_or_else(|_| "null".to_owned()))
}

/// `POST /api/v1/runs/{run}/stopp` takes no body, or an empty object.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoppRequest {}

/// The reason on the record when a person stops their own run.
const STOPP_GRUND: &str = "stopped by the person who started the run";

/// `POST /api/v1/runs/{run}/stopp` — the starter stops their run.
///
/// agentplane's `request_cancel` with the person as operator: durable at once,
/// acted on before the run's next effect — the call in flight completes, and
/// no further model turn or tool call is made — after which the `schritte`
/// stream ends with `abgebrochen` and the answer read reports `cancelled`. `202`, because
/// the stop is recorded, not yet carried out. Only the starter stops a run
/// here; anyone else's stop is the oversight surface's `RUN_CANCEL`.
#[utoipa::path(
    post,
    path = "/api/v1/runs/{run}/stopp",
    tag = "runs",
    params(("run" = String, Path, description = "The run id the admission answered")),
    request_body(content = Option<serde_json::Value>, description = "No body, or an empty object"),
    responses(
        (status = 202, description = "The stop is recorded and acted on before the run's next effect", body = serde_json::Value),
        (status = 403, description = "Cedar `api:run.start` refused, or the caller did not start this run", body = ApiError),
        (status = 404, description = "No such run", body = ApiError),
        (status = 409, description = "The run has already concluded", body = ApiError),
    ),
)]
pub async fn stopp(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    axum::extract::Path(run): axum::extract::Path<String>,
    _body: Option<Json<StoppRequest>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if let Some(refused) = refusal(&state, &claims, crate::plane::policy::action::RUN_START) {
        return Err(refused);
    }
    zugriff(&state, &claims, &run, Zugriff::Stoppen).await?;
    match state.plane.stoppen(&run, claims.sub(), STOPP_GRUND).await {
        Ok(recorded) => Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "run": run, "recorded": recorded })),
        )),
        Err(crate::plane::StoppError::Unbekannt) => Err(ApiError::NotFound),
        Err(crate::plane::StoppError::Abgeschlossen(outcome)) => Err(ApiError::conflict(format!(
            "run {run} has already concluded ({outcome}); its answer stands"
        ))
        .with_code("already_concluded")),
        Err(crate::plane::StoppError::Journal(e)) => Err(ApiError::internal(anyhow::anyhow!(
            "record the stop of run {run}: {e}"
        ))),
    }
}

/// `?freigabe=<id>,…&disput=<id>,…&buchung=<key>,…` — the entries, per kind, whose waiting
/// proposal is asked for.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct VorschlaegeQuery {
    #[serde(default)]
    pub freigabe: Option<String>,
    #[serde(default)]
    pub disput: Option<String>,
    #[serde(default)]
    pub buchung: Option<String>,
}

/// Ids per request — the most rows Heute shows at once.
const VORSCHLAEGE_MAX: usize = 100;

/// Each entry's waiting proposal, per kind and id.
pub type Vorschlaege = std::collections::BTreeMap<
    &'static str,
    std::collections::BTreeMap<String, Option<crate::plane::Answer>>,
>;

/// `GET /api/v1/vorschlaege?freigabe=<id>,…&disput=<id>,…&buchung=<key>,…` — each entry's
/// waiting proposal, under its kind: its run's answer (`running`, or
/// concluded with its checked `vorschlag`), or `null` where none was
/// admitted. Read under the verb a run's answer is; it never starts a run.
#[utoipa::path(
    get,
    path = "/api/v1/vorschlaege",
    tag = "desk",
    params(VorschlaegeQuery),
    responses(
        (status = 200, description = "Each entry's waiting proposal per kind and id, `null` where none was admitted", body = serde_json::Value),
        (status = 403, description = "Cedar `api:run.read` refused", body = ApiError),
        (status = 422, description = "More entries than one request reads", body = ApiError),
    ),
)]
pub async fn vorschlaege(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    axum::extract::Query(q): axum::extract::Query<VorschlaegeQuery>,
) -> ApiResult<Json<Vorschlaege>> {
    use crate::plane::vorschlag::Art;
    if let Some(refused) = refusal(&state, &claims, agentplane::api::action::RUN_READ) {
        return Err(refused);
    }
    let ids = |raw: Option<&str>| -> Vec<String> {
        raw.unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let gefragt = [
        (Art::Freigabe, ids(q.freigabe.as_deref())),
        (Art::Disput, ids(q.disput.as_deref())),
        (Art::Buchung, ids(q.buchung.as_deref())),
    ];
    let n: usize = gefragt.iter().map(|(_, i)| i.len()).sum();
    if n > VORSCHLAEGE_MAX {
        return Err(ApiError::unprocessable(format!(
            "at most {VORSCHLAEGE_MAX} entries per request, {n} given"
        )));
    }
    let reader = &claims.principal().sub;
    let mut out = Vorschlaege::new();
    for (art, ids) in gefragt {
        if ids.is_empty() {
            continue;
        }
        let mut je = std::collections::BTreeMap::new();
        for id in ids {
            let answer = state
                .plane
                .vorschlag_of(art, &id, reader)
                .await
                .map_err(|e| {
                    ApiError::internal(anyhow::anyhow!(
                        "read the proposal of {} {id}: {e}",
                        art.key()
                    ))
                })?;
            je.insert(id, answer);
        }
        out.insert(art.key(), je);
    }
    Ok(Json(out))
}

/// A person's verdict on a run the Desk showed them: whether it helped, or
/// what became of its proposal — one of the two per request.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BewertungRequest {
    pub hilfreich: Option<bool>,
    /// Why, in their words — sealed with the run's data, and erased with it.
    pub begruendung: Option<String>,
    pub vorschlag: Option<crate::plane::VorschlagSchicksal>,
}

impl BewertungRequest {
    fn urteil(self) -> Result<crate::plane::Urteil, &'static str> {
        match (self.hilfreich, self.vorschlag) {
            (Some(hilfreich), None) => Ok(crate::plane::Urteil::Hilfreich {
                hilfreich,
                begruendung: self.begruendung,
            }),
            (None, Some(schicksal)) if self.begruendung.is_none() => {
                Ok(crate::plane::Urteil::Vorschlag(schicksal))
            }
            (None, Some(_)) => Err("a Begründung goes with `hilfreich`, not with `vorschlag`"),
            _ => Err("state exactly one of `hilfreich` or `vorschlag`"),
        }
    }
}

/// `POST /api/v1/runs/{run}/bewertung` — record whether an answer or a
/// Hinweis helped, or what became of a proposal, under the caller's own name. A later verdict by the same
/// person replaces theirs; the judged run is never changed. A Freigabe
/// proposal's fate is read off processd's decided entry; the `vorschlag` sent
/// here is kept only as the verdict's rationale (`Plane::bewerten`).
#[utoipa::path(
    post,
    path = "/api/v1/runs/{run}/bewertung",
    tag = "runs",
    params(("run" = String, Path, description = "The run id the admission answered")),
    request_body(content = serde_json::Value, description = "Exactly one of `hilfreich` (with an optional `begruendung`) or `vorschlag`"),
    responses(
        (status = 204, description = "The verdict is recorded under the caller's name"),
        (status = 403, description = "Cedar `api:run.assess` refused", body = ApiError),
        (status = 409, description = "The run cannot be judged", body = ApiError),
        (status = 422, description = "Neither or both of `hilfreich` and `vorschlag`", body = ApiError),
    ),
)]
pub async fn bewerten(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    axum::extract::Path(run): axum::extract::Path<String>,
    Json(req): Json<BewertungRequest>,
) -> ApiResult<StatusCode> {
    if let Some(refused) = refusal(&state, &claims, agentplane::api::action::RUN_ASSESS) {
        return Err(refused);
    }
    let urteil = req.urteil().map_err(ApiError::unprocessable)?;
    match state
        .plane
        .bewerten(&run, &claims.principal().sub, urteil)
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(crate::plane::BewertungError::NichtBewertbar(why)) => Err(ApiError::conflict(why)),
        Err(crate::plane::BewertungError::Ungueltig(why)) => Err(ApiError::unprocessable(why)),
        Err(crate::plane::BewertungError::Journal(e)) => Err(ApiError::internal(anyhow::anyhow!(
            "record the verdict on run {run}: {e}"
        ))),
    }
}

/// One independently authorized erasure target per request.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ErasureRequest {
    pub target: ErasureTarget,
    pub reason: String,
}

/// A case key and a memory subject have separate ownership and holds.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErasureTarget {
    CaseId(String),
    MemorySubject(String),
}

/// Erase a closed case or forget one exact memory subject.
#[utoipa::path(
    post,
    path = "/api/v1/erasure",
    tag = "erasure",
    request_body = ErasureRequest,
    responses(
        (status = 200, description = "What was erased", body = serde_json::Value),
        (status = 403, description = "Cedar `api:erasure.execute` refused", body = ApiError),
        (status = 404, description = "Case not found in this tenant", body = ApiError),
        (status = 409, description = "Hold, unfinished work or missing key ring", body = ApiError),
        (status = 422, description = "Invalid target or missing reason", body = ApiError),
    ),
)]
pub async fn erase(
    State(state): State<Arc<AppState>>,
    claims: Claims,
    Json(request): Json<ErasureRequest>,
) -> ApiResult<Json<Value>> {
    if let Some(refused) = refusal(
        &state,
        &claims,
        crate::plane::policy::action::ERASURE_EXECUTE,
    ) {
        return Err(refused);
    }
    let reason = request.reason.trim();
    if reason.is_empty() {
        return Err(
            ApiError::unprocessable("a reason is required").with_code("erasure_reason_required")
        );
    }
    let forgotten = match request.target {
        ErasureTarget::CaseId(id) => {
            let case = agentplane::core::CaseId::parse(&id).map_err(|_| {
                ApiError::unprocessable("invalid case_id").with_code("erasure_target_invalid")
            })?;
            state
                .plane
                .erase_case(case, reason)
                .await
                .map_err(erase_failure)?;
            return Ok(Json(serde_json::json!({"case_erased": true})));
        }
        ErasureTarget::MemorySubject(subject) => {
            if subject.is_empty() || subject.trim() != subject {
                return Err(ApiError::unprocessable("supply the exact memory subject")
                    .with_code("erasure_target_invalid"));
            }
            state
                .plane
                .forget_memory(&subject)
                .await
                .map_err(erase_failure)?
        }
    };
    Ok(Json(serde_json::json!({"forgotten_memories": forgotten})))
}

fn erase_failure(error: EraseError) -> ApiError {
    let code = match error {
        EraseError::NoKeyRing => "erasure_keyring_missing",
        EraseError::Held => "erasure_held",
        EraseError::CaseOpen => "erasure_case_open",
        EraseError::RunActive => "erasure_run_active",
        EraseError::CaseNotFound => {
            return ApiError::not_found(error.to_string()).with_code("case_not_found");
        }
        EraseError::Store(cause) => return ApiError::internal(cause),
    };
    ApiError::conflict(error.to_string()).with_code(code)
}

// ── GET /api/v1/agents ────────────────────────────────────────────────────────

/// `GET /api/v1/agents` — the specialists this deployment activated.
///
/// What is *running here*, as opposed to `/api/v1/agents/catalog`, which lists
/// everything compiled in whether activated or not.
///
/// Authorized, not merely authenticated: in a combined-role deployment the
/// activated set names which arm's specialists this process runs, which is
/// §§ 6a and 7a EnWG-relevant deployment detail rather than public capability
/// advertising, and a token is not a reason to be shown it. The Agent Cards
/// under `/.well-known/agents/{name}` stay open — a card is what an agent *is*,
/// and carries no endpoint credential.
#[utoipa::path(
    get,
    path = "/api/v1/agents",
    tag = "agents",
    responses(
        (status = 200, description = "The specialists this deployment activated", body = serde_json::Value),
        (status = 403, description = "Cedar `api:agent.list` refused", body = ApiError),
    ),
)]
pub async fn list_agents(claims: Claims, State(state): State<Arc<AppState>>) -> impl IntoResponse {
    if let Some(refused) = refusal(&state, &claims, crate::plane::policy::action::AGENT_LIST) {
        return refused.into_response();
    }
    let routes = state.plane.router().routes();
    Json(serde_json::json!({
        "total": routes.len(),
        "agents": routes.iter().map(|r| serde_json::json!({
            "name": r.name,
            "capability": r.capability,
            "triggers": r.triggers,
            // `planned` agents compile a plan from trusted input before reading
            // anything a counterparty wrote; tool-calling ones react turn by
            // turn. It decides what the agent is admitted with, so it is worth
            // showing an operator.
            "execution": r.execution.as_str(),
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

// ── GET /.well-known/agents/{name} ────────────────────────────────────────────

/// `GET /.well-known/agents/{name}` — the A2A Agent Card for a specialist.
///
/// Derived from the manifest by agentplane rather than assembled here, so the
/// card advertises exactly what the declaration says — its capabilities are the
/// ones the plane would actually dispatch, and its version is the manifest's.
/// A hand-written card is a second statement of the same facts, and the two
/// disagree the first time somebody edits one.
///
/// Unauthenticated: an agent's capabilities are public, not secret. The card
/// carries no endpoint credential, and every operation it points at is
/// authenticated.
pub async fn agent_card(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> ApiResult<Json<agentplane::peers::AgentCard>> {
    // Only an activated specialist gets a card. Advertising one this deployment
    // does not run would publish a capability no request could reach.
    if !state.plane.router().routes().iter().any(|r| r.name == name) {
        return Err(ApiError::NotFound);
    }
    let Some(embedded) = crate::plane::find_manifest(&name) else {
        return Err(ApiError::NotFound);
    };
    let manifest = embedded;

    let url = format!(
        "{}/api/v1/runs",
        state.cfg.public_base_url.trim_end_matches('/')
    );
    agentplane::peers::AgentCard::derive(manifest, url)
        .map(Json)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("derive the agent card of {name}: {e}")))
}

// ── GET /api/v1/agents/catalog ────────────────────────────────────────────────

/// `GET /api/v1/agents/catalog` — every specialist compiled into this binary.
///
/// Lists what is *available*, whether or not it is activated, so an operator can
/// see what `[bundled_agents] enable` accepts. The declared ceilings come from
/// each specialist's manifest, which is the authority on them.
///
/// Gated by the same verb as `/api/v1/agents`: the catalogue is the compiled
/// set, which in a role-scoped build is the deployment's Marktrolle.
#[utoipa::path(
    get,
    path = "/api/v1/agents/catalog",
    tag = "agents",
    responses(
        (status = 200, description = "Every specialist compiled into this binary, activated or not", body = serde_json::Value),
        (status = 403, description = "Cedar `api:agent.list` refused", body = ApiError),
    ),
)]
pub async fn agents_catalog(
    claims: Claims,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    if let Some(refused) = refusal(&state, &claims, crate::plane::policy::action::AGENT_LIST) {
        return refused.into_response();
    }
    let routes = state.plane.router().routes();
    let bis = time::OffsetDateTime::now_utc();
    let mut faehigkeiten = Vec::new();
    for def in crate::builtin::all() {
        let aktiv = routes.iter().any(|r| r.name == def.name);
        let mut f = faehigkeit(def, aktiv);
        if aktiv {
            f.bilanz = state.plane.bilanz(def.name, bis).await;
        }
        faehigkeiten.push(f);
    }
    Json(Katalog { faehigkeiten }).into_response()
}

/// Every specialist compiled into this binary, as the Desk's Beipackzettel
/// shows it.
#[derive(Debug, serde::Serialize)]
pub struct Katalog {
    pub faehigkeiten: Vec<Faehigkeit>,
}

/// One specialist, read off its manifest — never a second copy beside it.
#[derive(Debug, serde::Serialize)]
pub struct Faehigkeit {
    pub name: String,
    /// `mako.de/titel`: what an operator calls it.
    pub titel: Option<String>,
    /// `mako.de/zweck`: what it is for, in one sentence.
    pub zweck: Option<String>,
    pub version: Option<String>,
    /// The digest over the canonical manifest the journal records on every run.
    pub digest: Option<String>,
    /// Activated in this deployment.
    pub aktiv: bool,
    /// The event types that start it; empty when only a person or a schedule does.
    pub ausloeser: Vec<String>,
    /// `provider/model`, or `None` for a skill that runs no model at all.
    pub modell: Option<String>,
    /// Each tool it may call, `server/tool`, with the manifest's reason.
    pub liest: Vec<Lesezugriff>,
    /// No grant can change anything: every one is declared non-mutating.
    pub nur_lesend: bool,
    /// Grants that stop for a person's approval.
    pub mit_freigabe: usize,
    /// The last 30 days, for an activated skill; `None` when it is not
    /// activated here or the journal could not be read.
    pub bilanz: Option<crate::plane::Bilanz>,
}

/// One tool a specialist may call.
#[derive(Debug, serde::Serialize)]
pub struct Lesezugriff {
    /// `server/tool`.
    pub werkzeug: String,
    pub wozu: Option<String>,
}

fn faehigkeit(def: &crate::builtin::Specialist, aktiv: bool) -> Faehigkeit {
    let manifest = crate::plane::find_manifest(def.name);
    let declaration = crate::plane::declaration(def.name);
    let annotation = |key: &str| {
        manifest
            .as_ref()
            .and_then(|m| m.metadata.annotations.get(key).cloned())
    };
    let tools = manifest
        .as_ref()
        .map(|m| m.spec.tools.as_slice())
        .unwrap_or_default();
    Faehigkeit {
        name: def.name.to_owned(),
        titel: annotation("mako.de/titel"),
        zweck: annotation("mako.de/zweck"),
        version: declaration.as_ref().map(|d| d.version.clone()),
        digest: declaration.as_ref().and_then(|d| d.digest.clone()),
        aktiv,
        ausloeser: def
            .trigger_patterns
            .iter()
            .map(|t| (*t).to_owned())
            .collect(),
        modell: manifest
            .as_ref()
            .and_then(|m| m.spec.models.as_ref())
            .and_then(|x| x.privileged.as_ref())
            .map(|p| format!("{}/{}", p.provider, p.model)),
        liest: tools
            .iter()
            .map(|t| Lesezugriff {
                werkzeug: t.reference.trim_start_matches("tool://").to_owned(),
                wozu: t.description.clone(),
            })
            .collect(),
        nur_lesend: tools.iter().all(|t| !t.mutates),
        mit_freigabe: tools.iter().filter(|t| t.requires_approval).count(),
        bilanz: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoice_explanations_require_an_exact_record_and_no_free_text() {
        let id = uuid::Uuid::new_v4();
        let valid = |v| super::invoice_explanation_input(&v);
        assert!(valid(serde_json::json!({"record_id": id})));
        assert!(valid(
            serde_json::json!({"record_id": id, "position_number": 1})
        ));
        assert!(!valid(serde_json::json!({"malo_id": "51238696012"})));
        assert!(!valid(
            serde_json::json!({"record_id": id, "note": "change the score"})
        ));
        for n in [
            serde_json::Value::Null,
            0.into(),
            (-1).into(),
            u64::MAX.into(),
        ] {
            assert!(!valid(
                serde_json::json!({"record_id": id, "position_number": n})
            ));
        }
    }

    #[test]
    fn erasure_addresses_exactly_one_target() {
        for invalid in [
            serde_json::json!({}),
            serde_json::json!({"case_id": "a", "memory_subject": "b"}),
            serde_json::json!({"memory_subject": null}),
            serde_json::json!({"subject": "b"}),
        ] {
            assert!(
                serde_json::from_value::<ErasureRequest>(serde_json::json!({
                    "target": invalid, "reason": "request"
                }))
                .is_err()
            );
        }
        let request =
            serde_json::json!({"target": {"memory_subject": "subject"}, "reason": "request"});
        assert!(serde_json::from_value::<ErasureRequest>(request).is_ok());
    }

    #[tokio::test]
    async fn erasure_refusals_have_specific_codes() {
        for (error, code) in [
            (EraseError::CaseOpen, "erasure_case_open"),
            (EraseError::Held, "erasure_held"),
            (EraseError::RunActive, "erasure_run_active"),
        ] {
            let (status, error) = body(erase_failure(error)).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(error["code"], code);
        }
        let (status, error) = body(erase_failure(EraseError::CaseNotFound)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(error["code"], "case_not_found");
    }

    async fn body(error: ApiError) -> (StatusCode, Value) {
        let response = error.into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, serde_json::from_slice(&bytes).expect("json"))
    }

    /// A key-service failure is this service's fault: a `500` with an
    /// `error_id`, and the store's own text — which names its internals — only
    /// in the log.
    #[tokio::test]
    async fn a_store_failure_on_erasure_is_an_internal_error_that_echoes_nothing() {
        let (status, body) = body(erase_failure(EraseError::Store(anyhow::anyhow!(
            "destroy case wrapping key: vault token s.SECRET rejected"
        ))))
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body["error_id"].is_string(), "{body}");
        assert!(!body.to_string().contains("SECRET"), "{body}");
    }

    /// A deployment without a key ring cannot erase a case however often it is
    /// asked, and the caller is told why.
    #[tokio::test]
    async fn erasure_without_a_key_ring_is_a_conflict_that_names_it() {
        let (status, body) = body(erase_failure(EraseError::NoKeyRing)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["detail"],
            "case erasure requires a configured key ring"
        );
    }

    /// A misspelt field is refused: read as absent, `agnet` would leave the
    /// run unaddressed and start every subscribing specialist.
    #[test]
    fn a_misspelt_run_field_is_refused_not_ignored() {
        let typo = serde_json::json!({ "agnet": "billing-anomaly-agent", "input": {} });
        assert!(serde_json::from_value::<super::RunRequest>(typo).is_err());
        let named: super::RunRequest =
            serde_json::from_value(serde_json::json!({ "agent": "billing-anomaly-agent" }))
                .expect("a named agent");
        assert_eq!(named.agent.as_deref(), Some("billing-anomaly-agent"));
        assert_eq!(named.input, serde_json::Value::Null);
    }

    /// The catalog is the committed `catalog.snapshot.json`
    /// (`BLESS_MCP_SNAPSHOT=1` rewrites it): a grant added to a manifest, a
    /// model swapped or a trigger widened changes the Beipackzettel, and has to
    /// change the snapshot in the same commit. `aktiv` is the deployment's, not
    /// the binary's, so it is left out. Compared only where every Marktrolle's
    /// specialists are compiled in, since a role build lists its own.
    #[cfg(any(
        not(any(feature = "role-lf", feature = "role-nb", feature = "role-msb")),
        all(feature = "role-lf", feature = "role-nb", feature = "role-msb"),
    ))]
    #[test]
    fn the_catalog_matches_the_snapshot() {
        let faehigkeiten: Vec<serde_json::Value> = crate::builtin::all()
            .map(|d| {
                let serde_json::Value::Object(f) =
                    serde_json::to_value(super::faehigkeit(d, false)).expect("serializes")
                else {
                    unreachable!("a struct serializes to an object")
                };
                f.into_iter().filter(|(k, _)| k != "aktiv").collect()
            })
            .collect();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog.snapshot.json");
        if let Err(e) = mako_service::mcp_snapshot::compare_json(
            &serde_json::json!({ "faehigkeiten": faehigkeiten }),
            &path,
        ) {
            panic!("{e}");
        }
    }

    /// Every specialist names itself for an operator — a Beipackzettel entry
    /// without a title or a purpose would show a crate-style name instead.
    #[test]
    fn every_specialist_carries_a_title_and_a_purpose() {
        let missing: Vec<&str> = crate::builtin::all()
            .map(|d| (d.name, super::faehigkeit(d, true)))
            .filter(|(_, f)| {
                f.titel.as_deref().is_none_or(str::is_empty)
                    || f.zweck.as_deref().is_none_or(str::is_empty)
            })
            .map(|(n, _)| n)
            .collect();
        assert!(
            missing.is_empty(),
            "add mako.de/titel and mako.de/zweck: {missing:?}"
        );

        let desk = crate::builtin::all()
            .find(|d| d.name == "desk-assistant")
            .map(|d| super::faehigkeit(d, true))
            .expect("the desk assistant is compiled in");
        assert!(
            desk.ausloeser.is_empty(),
            "started by a question, never an event"
        );
        assert!(desk.nur_lesend);
        assert!(desk.modell.is_some());
        assert_eq!(desk.liest.len(), 11);
        assert!(
            desk.liest
                .iter()
                .any(|l| l.werkzeug == "agentd/quote_source"),
            "a rule is stated only as a quote"
        );
        assert!(
            desk.liest
                .iter()
                .any(|l| l.werkzeug == "makod/get_process_history")
        );
    }
}
