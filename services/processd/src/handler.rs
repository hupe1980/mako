//! Axum webhook handler for `processd` — the one inbound door.
//!
//! Receives the subscribed CloudEvents from `marktd`'s fan-out (HMAC-signed),
//! verifies the signature once and hands each event to every module whose
//! types it matches. One subscription, one delivery, one acknowledgement.
//!
//! ## Event routing
//!
//! 1. **Process read model** — every `de.mako.engine.*` lifecycle event is projected
//!    into `process_projections` first, for every role build
//!    ([`crate::obs::project::project`]).
//! 2. **Sperrauftrag queue** — `process.initiated` 17115 / 17117 opens a work
//!    order (`role-nb-*`, [`crate::sperr::handlers::ingest`]).
//! 3. **Decision modules**, by the role that owes the answer:
//!
//! | Trigger | Module | Cargo feature |
//! |---|---|---|
//! | `process.initiated` 55001, 55077, 44001 | NB Anmeldung STP | `role-nb-*` |
//! | `process.initiated` 55004, 44004 | NB Abmeldung STP (EBD `E_0607`) | `role-nb-*` |
//! | `process.initiated` 55042, 55051 | MSB-Wechsel the **NB** answers | `role-nb-*` |
//! | `versorgung.gap-detected` / `.eog-begonnen` / `.changed` | EoG gap closure | `role-nb-*` |
//! | `process.initiated` 55007, 55010 | LF answers to NB-initiated GPKE | `role-lf-*` |
//! | `process.initiated` 55039, 55168 | MSB-Wechsel the **MSB** answers | `role-msb-*` |
//! | `process.initiated` REQOTE PIDs | Operator-reviewed commercial offer | `role-msb-*` |
//! | `makoworkflow = wim-steuerungsauftrag` | §14a auto-ORDRSP | `role-msb-*` |
//! | *(anything else)* | *(ignored)* | — |
//!
//! The role split is load-bearing, not cosmetic: a Kündigung MSB (55039) is
//! MSBN → MSBA and never reaches the NB, and a Steuerungsauftrag ORDRSP is the
//! MSB's answer. Compiling either into an NB binary inverts the § 7 EnWG
//! separation the features exist for.

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use secrecy::ExposeSecret;
use tracing::{debug, warn};

/// The ESA module answers only in an MSB build — serving an ESA is an MSB
/// obligation (§34 Abs. 2 S. 2 Nr. 10 MsbG), and no NB or LF ever receives one.
#[cfg(feature = "role-msb")]
use crate::esa_module;
#[cfg(any(
    feature = "role-nb-strom",
    feature = "role-nb-gas",
    feature = "role-msb"
))]
use crate::msb_module;
use crate::server::ProcessdState;

/// Every `process.initiated` PID this build answers.
///
/// Derived from the same `cfg` gates the router uses, so it *is* the § 7 EnWG
/// separation rather than a description of it: a `nb-only` binary that listed
/// an LF or MSB PID here would be listing one it actually answers.
/// `tests/it/role_separation.rs` asserts the set per role build.
#[must_use]
pub fn answerable_pids() -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();

    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    {
        // GPKE / GeLi Gas Anmeldung and Abmeldung STP.
        pids.extend(crate::nb_module::answered_pids());
        // MSB-Wechsel PIDs the NB owes an answer to.
        pids.extend_from_slice(crate::msb_module::NB_ANSWERED_PIDS);
    }
    #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
    pids.extend(crate::lf_module::lf_antwort_processes().map(|p| p.trigger_pid));
    #[cfg(feature = "role-msb")]
    {
        pids.extend_from_slice(crate::msb_module::MSB_ANSWERED_PIDS);
        pids.extend_from_slice(mako_wim::preisanfrage::REQOTE_PIDS);
        // WiM Teil 2 Kap. 4 — serving an ESA is a mandatory Zusatzleistung
        // (§34 Abs. 2 S. 2 Nr. 10 MsbG), so an MSB build always owes these.
        pids.extend_from_slice(crate::esa_module::ESA_ANSWERED_PIDS);
    }

    pids.sort_unstable();
    pids.dedup();
    pids
}

/// WiM Steuerungsauftrag confirmation window in Werktage (BK6-24-174) — the
/// Frist `makod` registers as `mako_wim::STEUERUNGSAUFTRAG_DEADLINE_LABEL`.
#[cfg(feature = "role-msb")]
const STEUERUNGSAUFTRAG_ANTWORT_FRIST_WT: u32 = 5;

/// `POST /webhook` — receive a `de.mako.engine.*` event from `marktd`.
pub async fn handle_webhook(
    State(state): State<ProcessdState>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    // ── 1. Verify HMAC signature ──────────────────────────────────────────
    let inbound_secret = (*state.inbound_secret).as_ref().map(|s| s.expose_secret());
    // The shared verifier also refuses a stale `webhook-timestamp`, so a
    // captured POST cannot be replayed into the projection.
    if let Err(err) =
        mako_service::webhook::verify_configured_request(inbound_secret, &headers, &body)
    {
        warn!(%err, "processd: inbound webhook refused");
        return StatusCode::from(err).into_response();
    }

    // ── 2. Parse JSON body ────────────────────────────────────────────────
    let event: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(e) => e,
        Err(err) => {
            warn!(%err, "processd: failed to parse CloudEvent");
            return mako_service::ApiError::bad_request("the body is not a JSON CloudEvent")
                .into_response();
        }
    };

    let occurred_at = match crate::obs::project::occurrence_time(&event) {
        Ok(at) => at,
        Err(err) => {
            return mako_service::ApiError::bad_request(err.to_string())
                .with_code("invalid_event_time")
                .into_response();
        }
    };

    let ce_type = event["type"].as_str().unwrap_or("").to_owned();

    if let Err(error) = crate::briefing::observe(
        &state.pool,
        &state.tenant,
        &state.identitaet,
        inbound_secret.is_some(),
        &event,
        occurred_at,
    )
    .await
    {
        return error.into_response();
    }

    #[cfg(feature = "role-msb")]
    if ce_type == mako_events::mako::PROCESS_INITIATED {
        let pid = |v: &serde_json::Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
        let payload = pid(&event["data"]["pid"]);
        let envelope = pid(&event["makopid"]);
        if let Some(workflow) = payload
            .and_then(mako_wim::request_workflow)
            .or_else(|| envelope.and_then(mako_wim::request_workflow))
        {
            if inbound_secret.is_none() {
                return mako_service::ApiError::unauthorized("a REQOTE requires a signed receipt")
                    .with_code("request_receipt_unverified")
                    .into_response();
            }
            if payload != envelope
                || event["makoworkflow"] != workflow
                || event["source"] != mako_service::source("marktd", &state.tenant)
            {
                return mako_service::ApiError::unprocessable("invalid REQOTE receipt identity")
                    .with_code("request_receipt_invalid")
                    .into_response();
            }
        }
    }
    #[cfg(feature = "role-msb")]
    if ce_type == mako_events::mako::PROCESS_INITIATED
        && (matches!(event["makopid"].as_u64(), Some(55_168 | 44_168))
            || matches!(event["data"]["pid"].as_u64(), Some(55_168 | 44_168)))
    {
        if inbound_secret.is_none() {
            return mako_service::ApiError::unauthorized(
                "the gMSB inquiry requires a signed receipt",
            )
            .with_code("assignment_receipt_unverified")
            .into_response();
        }
        if event["source"] != mako_service::source("marktd", &state.tenant)
            || event["makopid"] != event["data"]["pid"]
            || event["makoworkflow"] != "wim-device-change"
            || crate::msb_module::MsbWechselPayload::parse(&event).is_none()
        {
            return mako_service::ApiError::unprocessable("invalid gMSB inquiry identity")
                .with_code("assignment_receipt_invalid")
                .into_response();
        }
        if !event["data"]["own_mp_id"]
            .as_str()
            .is_some_and(|p| state.identitaet.is_msb(p))
        {
            return StatusCode::NO_CONTENT.into_response();
        }
    }

    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    let lfz_handoff = if ce_type == mako_events::mako::PROCESS_COMPLETED
        && matches!(event["makopid"].as_u64(), Some(44_002 | 55_002 | 55_078))
        && event["data"]["displaced_assignments"]
            .as_array()
            .is_some_and(|d| !d.is_empty())
        && let Some(nb) = &state.nb
    {
        if inbound_secret.is_none() {
            return mako_service::ApiError::unauthorized(
                "the LFZ handoff requires a signed confirmation",
            )
            .into_response();
        }
        let gas = event["makopid"] == 44_002;
        let workflow = if gas {
            "geli-gas-supplier-change"
        } else {
            "gpke-supplier-change"
        };
        if event["source"] != mako_service::source("marktd", &state.tenant)
            || event["makoworkflow"] != workflow
            || event["data"]["pid"] != event["makopid"]
            || event["data"]["accepted"].as_bool() != Some(true)
        {
            return mako_service::ApiError::unprocessable(
                "LFZ duties require the original accepted supplier confirmation",
            )
            .with_code("assignment_receipt_invalid")
            .into_response();
        }
        if !event["data"]["grid_operator"]
            .as_str()
            .is_some_and(|id| state.identitaet.is_nb(id))
            || gas && !cfg!(feature = "role-nb-gas")
            || !gas && !cfg!(feature = "role-nb-strom")
        {
            return StatusCode::NO_CONTENT.into_response();
        }
        let Some((id, malo)) = event["subject"]
            .as_str()
            .and_then(|id| id.parse::<uuid::Uuid>().ok())
            .zip(event["data"]["malo_id"].as_str())
        else {
            return mako_service::ApiError::unprocessable(
                "missing originating supplier confirmation",
            )
            .into_response();
        };
        Some((nb, gas, id, malo))
    } else {
        None
    };

    // ── 2a. Process read model ────────────────────────────────────────────
    // Ahead of every decision module: a lost `process.initiated` leaves no
    // projection and no deadline, and the process can then breach in silence.
    // A failed write is therefore not acknowledged — the fan-out redelivers,
    // and every module below is idempotent against a redelivery.
    match crate::obs::project::project(&state.obs, &event).await {
        Ok(crate::obs::project::Projected::Beendet {
            pid,
            eingriff: Some(eingriff),
        }) => crate::metrics::record_beendet(pid, eingriff),
        Ok(_) => {}
        Err(err @ crate::obs::error::ObsError::ConflictingProjection(_)) => {
            return mako_service::ApiError::conflict(err.to_string())
                .with_code("projection_context_conflict")
                .into_response();
        }
        Err(err) => {
            return mako_service::ApiError::internal(
                anyhow::Error::from(err)
                    .context("processd obs: projection failed — fan-out will redeliver"),
            )
            .into_response();
        }
    }

    // ── 2a'. Klärfälle ─────────────────────────────────────────────────────
    // After the read model, whose deadline the case reads; not acknowledged on
    // failure, and the upsert makes a redelivery attach instead of opening.
    if let Some(signal) = crate::klaerfall::signal_of(&event)
        && let Err(err) =
            crate::klaerfall::open_or_attach(&state.pool, &state.tenant, &signal, occurred_at).await
    {
        return mako_service::ApiError::internal(
            anyhow::Error::from(err)
                .context("processd: Klärfall write failed — fan-out will redeliver"),
        )
        .into_response();
    }

    // ── 2b. Sperr-/Entsperrauftrag queue (ORDERS 17115 / 17117) ───────────
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    match crate::sperr::handlers::ingest(&state.pool, &state.tenant, &event, occurred_at).await {
        Ok(Some(resp)) => return resp,
        Ok(None) => {}
        Err(e) => return e.into_response(),
    }

    // ── 3. Route by event type ────────────────────────────────────────────
    // 3a. EoG gap-closure automation (§36/§38 EnWG, NB role) — consumes the
    //     de.mako.markt.versorgung.* triggers before the process.initiated guard.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    if ce_type == mako_events::markt::VERSORGUNG_GAP_DETECTED
        || ce_type == mako_events::markt::VERSORGUNG_EOG_BEGONNEN
        || ce_type == mako_events::markt::VERSORGUNG_CHANGED
    {
        use crate::eog_module;
        return match eog_module::handle_versorgung_event(
            &event,
            &state.eog,
            &state.marktd,
            &state.makod,
            &state.pool,
            &state.tenant,
            &state.identitaet,
        )
        .await
        {
            Ok(_) => StatusCode::OK.into_response(),
            Err(e) => {
                mako_service::ApiError::internal(e.context("processd EoG: event handling failed"))
                    .into_response()
            }
        };
    }

    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    if let Some((nb, gas, id, malo)) = lfz_handoff {
        let command = mako_markt::makod_client::ForwardCommand {
            command: if gas {
                mako_markt::commands::GELI_ZUORDNUNG_AUFHEBEN
            } else {
                mako_markt::commands::GPKE_ZUORDNUNG_AUFHEBEN
            }
            .into(),
            marktrolle: Some(if gas { "GNB" } else { "NB" }.into()),
            malo_id: Some(malo.into()),
            melo_id: None,
            payload: serde_json::json!({"anmeldung_process_id": id}),
        };
        return match nb
            .makod
            .resume_command(&format!("processd-lfz-{id}"), &command, None)
            .await
        {
            Ok(ack) if ack.process_id == id => StatusCode::OK.into_response(),
            Ok(_) => mako_service::ApiError::internal(anyhow::anyhow!(
                "LFZ dispatch acknowledged a different application"
            ))
            .into_response(),
            Err(e) => mako_service::ApiError::internal(e).into_response(),
        };
    }

    // 3b. The LFA answered the NB's Anfrage zur Beendigung der Zuordnung — or
    //     its 09:00 window lapsed, which „gilt … als Bestätigung nach Fall a)".
    //     Ahead of the `process.initiated` guard because it resumes a decision
    //     rather than opening one: `E_0623` Prüfschritte 30–50 read this answer,
    //     and the Anmeldung is unanswerable until it lands.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    if ce_type == mako_events::mako::ABMELDEANFRAGE_BEANTWORTET {
        use crate::nb_module;
        if let Some(ref nb) = state.nb {
            return match nb_module::resume_after_lfa_antwort(
                &event,
                &nb.config,
                &nb.reader,
                &nb.makod,
                &nb.repo,
                &nb.queue,
                &nb.pending,
            )
            .await
            {
                Ok(_) => StatusCode::OK.into_response(),
                Err(e) => mako_service::ApiError::internal(
                    anyhow::anyhow!(e).context("processd NB: Abmeldeanfrage resume failed"),
                )
                .into_response(),
            };
        }
        return StatusCode::NO_CONTENT.into_response();
    }

    if ce_type != mako_events::mako::PROCESS_INITIATED {
        debug!(ce_type, "processd: non-initiated event ignored");
        return StatusCode::NO_CONTENT.into_response();
    }

    // ── 4a. NB Neuanlage (55600/55601) ────────────────────────────────────
    //
    // Ahead of the NB module because a Neuanlage is not a one-shot decision:
    // `E_0608` runs a 60-Werktage identification Prüflauf, so the event opens a
    // case rather than producing an answer.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    {
        use crate::neuanlage_module;
        if let Some(ref nb) = state.nb {
            match neuanlage_module::handle_process_initiated(
                &event,
                &state.neuanlage,
                &state.pool,
                &nb.makod,
            )
            .await
            {
                Ok(true) => return StatusCode::OK.into_response(),
                Ok(false) => {}
                Err(e) => {
                    return mako_service::ApiError::internal(
                        e.context("processd Neuanlage: evaluation error"),
                    )
                    .into_response();
                }
            }
        }
    }

    // ── 4b. NB module ─────────────────────────────────────────────────────
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    {
        use crate::nb_module;
        if let Some(ref nb) = state.nb {
            match nb_module::evaluate_and_decide(
                &event,
                &nb.config,
                &nb.reader,
                nb.einsd.as_ref(),
                &nb.makod,
                &nb.repo,
                &nb.queue,
                &nb.pending,
            )
            .await
            {
                Ok(true) => return StatusCode::OK.into_response(),
                Ok(false) => {} // not an NB PID, fall through to LF module
                Err(e) => {
                    return mako_service::ApiError::internal(
                        anyhow::anyhow!(e).context("processd NB: evaluation error"),
                    )
                    .into_response();
                }
            }
        }
    }

    // ── 5. LF module ──────────────────────────────────────────────────────
    #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
    {
        use crate::lf_module;
        if let Some(ref lf) = state.lf {
            match lf_module::process_lf_antwort(
                &event, &lf.config, &lf.reader, &lf.makod, &lf.queue,
            )
            .await
            {
                Ok(true) => return StatusCode::OK.into_response(),
                Ok(false) => {} // not an LF PID
                Err(e) => {
                    return mako_service::ApiError::internal(
                        anyhow::anyhow!(e).context("processd LF: evaluation error"),
                    )
                    .into_response();
                }
            }
        }
    }
    // ── 6. MSB-Wechsel STP ──────────────────────────────────────────────────
    //
    // Which PIDs this build answers depends on the role it was compiled for:
    // the NB owes 55042 (Anmeldung, MSBN → NB) and 55051 (Ende MSB, MSBA → NB);
    // the MSB owes 55039 (Kündigung, MSBN → MSBA) and 55168
    // (Verpflichtungsanfrage, NB → gMSB).
    #[cfg(any(
        feature = "role-nb-strom",
        feature = "role-nb-gas",
        feature = "role-msb"
    ))]
    {
        let pid = event
            .get("makopid")
            .and_then(|v| v.as_u64())
            .or_else(|| event["data"].get("pid").and_then(|v| v.as_u64()))
            .unwrap_or(0) as u32;

        let mut answerable: Vec<u32> = Vec::new();
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        answerable.extend_from_slice(msb_module::NB_ANSWERED_PIDS);
        #[cfg(feature = "role-msb")]
        answerable.extend_from_slice(msb_module::MSB_ANSWERED_PIDS);

        // The recipient check only applies to the PIDs addressed *to the NB*
        // (55042 / 55051): those carry `grid_operator`, so a message for
        // another operator on a shared bus can be told apart. The MSB-answered
        // PIDs (55039 MSBN → MSBA, 55168 NB → gMSB) name the NB as the *sender*
        // or not at all, so filtering them on `nb_mp_id` would drop every one
        // this deployment legitimately receives.
        let addressed_here = |p: &msb_module::MsbWechselPayload| {
            !msb_module::NB_ANSWERED_PIDS.contains(&p.pid)
                || p.nb_mp_id.is_empty()
                || state.identitaet.is_nb(&p.nb_mp_id)
        };

        if answerable.contains(&pid)
            && let Some(payload) =
                msb_module::MsbWechselPayload::parse(&event).filter(addressed_here)
        {
            let queue = crate::pg::PgApprovalQueue::new(state.pool.clone());
            return match msb_module::handle_msb_wechsel(
                &msb_module::MsbModuleConfig::for_state(
                    &state.identitaet,
                    &state.tenant,
                    state.msb_auto_accept,
                    state.vertragd_url.clone(),
                    state.vertragd_api_key.clone(),
                ),
                payload,
                &state.marktd,
                &state.makod,
                &queue,
            )
            .await
            {
                Ok(()) => StatusCode::OK.into_response(),
                Err(e) => mako_service::ApiError::internal(
                    e.context("processd MSB: STP evaluation failed — fan-out will redeliver"),
                )
                .into_response(),
            };
        }
    }

    // ── 6b. ESA Wertebestellung (WiM Teil 2 Kap. 4) ───────────────────────
    //
    // The MSB's answers to an Energieserviceanbieter. Routed before the
    // Steuerungsauftrag block and keyed on its own PID set, which is disjoint
    // from every WiM Teil 1 PID the MSB module answers.
    #[cfg(feature = "role-msb")]
    {
        let pid = event
            .get("makopid")
            .and_then(|v| v.as_u64())
            .or_else(|| event["data"].get("pid").and_then(|v| v.as_u64()))
            .unwrap_or(0) as u32;
        if esa_module::ESA_ANSWERED_PIDS.contains(&pid) {
            let Some(msb_mp_id) = event["data"]["msb_mp_id"]
                .as_str()
                .filter(|id| !id.is_empty())
            else {
                return mako_service::ApiError::unprocessable("missing addressed MSB")
                    .with_code("invalid_esa_order")
                    .into_response();
            };
            if !state.identitaet.is_msb(msb_mp_id) {
                return StatusCode::NO_CONTENT.into_response();
            }
            let Some(payload) = esa_module::EsaOrderPayload::parse(&event) else {
                return mako_service::ApiError::unprocessable(
                    "invalid ESA order identity or receipt time",
                )
                .with_code("invalid_esa_order")
                .into_response();
            };
            let queue = crate::pg::PgApprovalQueue::new(state.pool.clone());
            let cfg = esa_module::EsaModuleConfig {
                msb_mp_id: msb_mp_id.to_owned(),
                tenant: state.tenant.clone(),
                auto_accept: state.esa_auto_accept,
                auto_reject: state.esa_auto_reject,
                accept_after_bindungsfrist: state.esa_accept_after_bindungsfrist,
            };
            return match esa_module::handle_esa_order(
                &cfg,
                payload,
                &state.marktd,
                &state.makod,
                &queue,
            )
            .await
            {
                Ok(()) => StatusCode::OK.into_response(),
                Err(e) => mako_service::ApiError::internal(
                    e.context("processd ESA: STP evaluation failed — fan-out will redeliver"),
                )
                .into_response(),
            };
        }
    }

    // ── 7. §14a Steuerungsauftrag auto-ORDRSP ─────────────────────────────
    //
    // When mako acts as MSB and receives a wim-steuerungsauftrag initiation,
    // auto-confirm if SteuerbareRessource.istFernschaltbar=true AND the
    // dispatched produktcode is in the contracted konfigurationsprodukte.
    //
    // GPKE Teil 3 Kap. 1.3: MSB MUST only confirm a Steuerungsauftrag for
    // products that are under contract.  Uncontracted produktcode → ablehnen.
    #[cfg(feature = "role-msb")]
    if event
        .get("makoworkflow")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        == "wim-steuerungsauftrag"
    {
        let process_id = event["subject"].as_str().unwrap_or("");
        let data = event.get("data").unwrap_or(&serde_json::Value::Null);
        let sr_id = data.get("sr_id").and_then(|v| v.as_str()).unwrap_or("");
        // The API-Webdienste `transactionId` the order arrived with: `makod`
        // finds the Steuerungsauftrag process by it, not by the process id.
        let tx_id = data.get("tx_id").and_then(|v| v.as_str()).unwrap_or("");
        // The dispatched produktcode is in the payload; empty means uncoded command.
        let dispatched_produktcode = data
            .get("produktcode")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // Fetch SR + contracted konfigurationsprodukte in parallel.
        let (sr_result, kp_result) = tokio::join!(
            state.marktd.get_steuerbare_ressource(sr_id),
            state.marktd.get_konfigurationsprodukte(sr_id),
        );

        // A marktd outage is not a business finding: only a genuine *absence* of
        // the SteuerbareRessource may escalate. A transport error answers 5xx so
        // the fan-out redelivers.
        if let Err(e) = &sr_result {
            return mako_service::ApiError::internal(anyhow::anyhow!(
                "processd: marktd SteuerbareRessource lookup for SR {sr_id} (process {process_id}) failed — fan-out will redeliver: {e}"
            ))
            .into_response();
        }
        if let Err(e) = &kp_result {
            return mako_service::ApiError::internal(anyhow::anyhow!(
                "processd: marktd Konfigurationsprodukte lookup for SR {sr_id} (process {process_id}) failed — fan-out will redeliver: {e}"
            ))
            .into_response();
        }

        let is_fernschaltbar: Option<bool> = if sr_id.is_empty() {
            None
        } else {
            sr_result.ok().flatten().and_then(|sr| {
                sr.get("ist_fernschaltbar")
                    .or_else(|| sr.get("istFernschaltbar"))
                    .and_then(|v| v.as_bool())
            })
        };

        // Check whether the dispatched produktcode is contracted.
        // If no konfigurationsprodukte are stored yet, we cannot confirm.
        // If konfigurationsprodukte is an empty array, no products are contracted.
        let contracted: Option<Vec<serde_json::Value>> = kp_result.ok().flatten();
        let produktcode_contracted = if dispatched_produktcode.is_empty() {
            // No produktcode in event — legacy: accept only if there's at least
            // one contracted product (non-empty konfigurationsprodukte).
            contracted.as_ref().is_some_and(|a| !a.is_empty())
        } else {
            contracted.as_ref().is_some_and(|arr| {
                arr.iter().any(|item| {
                    item.get("produktcode")
                        .and_then(|v| v.as_str())
                        .map(|code| code == dispatched_produktcode)
                        .unwrap_or(false)
                })
            })
        };

        // A swallowed dispatch failure drops the ORDRSP the AHB mandates, and the
        // fan-out has already marked the event delivered. Answer 5xx instead.
        let dispatch = |command: &'static str, key: &str, payload: serde_json::Value| {
            let cmd = mako_markt::makod_client::ForwardCommand {
                command: command.to_owned(),
                marktrolle: None,
                malo_id: None,
                melo_id: None,
                payload,
            };
            let idem_key = format!("{key}-{process_id}");
            async move { state.makod.post_command(&idem_key, &cmd).await }
        };

        // Escalations get an approval-queue row — a warn! alone leaves the
        // operator no surface and the ORDRSP unanswered.
        let sa_pid = event["makopid"]
            .as_u64()
            .or_else(|| event["data"]["pid"].as_u64())
            .unwrap_or(0) as i32;
        // The operator window is the WiM Steuerungsauftrag confirmation Frist —
        // 5 Werktage (BK6-24-174, the clock makod registers as
        // `mako_wim::STEUERUNGSAUFTRAG_DEADLINE_LABEL`) — less an hour of
        // headroom. An escalation must not expire before its own process.
        let sa_expires_at = {
            use mako_fristen::{HolidayCalendar, deadline_at_werktage};
            deadline_at_werktage(
                occurred_at,
                STEUERUNGSAUFTRAG_ANTWORT_FRIST_WT,
                HolidayCalendar::BdewMaKo,
            ) - time::Duration::hours(1)
        };
        let escalate = |reason: String| {
            // The CloudEvent subject is the process UUID. A non-UUID is a broken
            // producer contract: it must surface as an error, since acking it
            // would drop the escalation and the AHB-mandated ORDRSP with it.
            let entry = process_id.parse().map(|pid_uuid| {
                crate::pg::approval::ApprovalQueueEntry::pending(
                    pid_uuid,
                    sa_pid,
                    None,
                    reason,
                    sa_expires_at,
                    state.tenant.clone(),
                    "wim-steuerungsauftrag",
                )
                .with_commands(
                    mako_markt::commands::WIM_STEUERUNGSAUFTRAG_BESTAETIGEN,
                    mako_markt::commands::WIM_STEUERUNGSAUFTRAG_ABLEHNEN,
                    Some("MSB"),
                )
                // Both answers are addressed by the order's `tx_id`.
                .with_answer_payload(serde_json::json!({ "tx_id": tx_id }))
                .with_reject_payload(serde_json::json!({ "tx_id": tx_id }))
            });
            let queue = crate::pg::PgApprovalQueue::new(state.pool.clone());
            async move {
                match entry {
                    Ok(e) => queue.enqueue(&e).await.map_err(|e| e.to_string()),
                    Err(e) => Err(format!(
                        "Steuerungsauftrag CloudEvent subject {process_id:?} is not a \
                         process UUID ({e}) — cannot queue the escalation"
                    )),
                }
            }
        };

        let result: Result<(), String> = match (is_fernschaltbar, produktcode_contracted) {
            (Some(true), true) => {
                // Auto-confirm: SR is remote-switchable and produktcode is contracted.
                dispatch(
                    mako_markt::commands::WIM_STEUERUNGSAUFTRAG_BESTAETIGEN,
                    "steuerungsauftrag-bestaetigen",
                    serde_json::json!({
                        "process_id": process_id,
                        "tx_id": tx_id,
                        "auto_ordrsp": true,
                        "produktcode": dispatched_produktcode,
                    }),
                )
                .await
                .map(|_| {
                    debug!(
                        sr_id,
                        process_id,
                        produktcode = dispatched_produktcode,
                        "processd: Steuerungsauftrag auto-confirmed (istFernschaltbar=true, produktcode contracted)"
                    );
                })
                .map_err(|e| e.to_string())
            }
            (Some(true), false) => {
                // SR is remote-switchable but produktcode is NOT contracted — must ablehnen.
                // GPKE Teil 3 Kap. 1.3: dispatch only for contracted products.
                warn!(
                    sr_id,
                    process_id,
                    produktcode = dispatched_produktcode,
                    "processd: Steuerungsauftrag ablehnen — produktcode not in contracted konfigurationsprodukte (GPKE Teil 3 Kap. 1.3)"
                );
                dispatch(
                    mako_markt::commands::WIM_STEUERUNGSAUFTRAG_ABLEHNEN,
                    "steuerungsauftrag-ablehnen",
                    serde_json::json!({
                        "process_id": process_id,
                        "tx_id": tx_id,
                        "reason": "produktcode not in contracted konfigurationsprodukte (GPKE Teil 3 Kap. 1.3)",
                        "produktcode": dispatched_produktcode,
                    }),
                )
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
            }
            (Some(false), _) => {
                // SR is not remote-switchable — escalate to operator.
                warn!(
                    sr_id,
                    process_id,
                    "processd: Steuerungsauftrag escalated — istFernschaltbar=false; manual ORDRSP required"
                );
                escalate(format!(
                    "SteuerbareRessource {sr_id} has istFernschaltbar=false — manual ORDRSP required"
                ))
                .await
            }
            (None, _) => {
                // Unknown SR or marktd unavailable — escalate.
                warn!(
                    sr_id,
                    process_id,
                    "processd: Steuerungsauftrag escalated — SR not found in marktd or ist_fernschaltbar unknown"
                );
                escalate(format!(
                    "SteuerbareRessource {sr_id} not found in marktd or istFernschaltbar unknown"
                ))
                .await
            }
        };

        return match result {
            Ok(()) => StatusCode::OK.into_response(),
            Err(e) => mako_service::ApiError::internal(anyhow::anyhow!(e).context(format!(
                "processd: Steuerungsauftrag handling for SR {sr_id} (process {process_id}) failed"
            )))
            .into_response(),
        };
    }

    // Commercial REQOTEs are addressed to the receiving MSB.
    #[cfg(feature = "role-msb")]
    {
        let queue = crate::pg::PgApprovalQueue::new(state.pool.clone());
        match msb_module::handle_preisanfrage_reqote(
            &event,
            &state.identitaet,
            &state.tenant,
            &queue,
        )
        .await
        {
            Ok(true) => return StatusCode::OK.into_response(),
            Ok(false) => {} // not a REQOTE PID
            Err(e) => {
                return mako_service::ApiError::internal(
                    e.context("processd MSB: REQOTE handling failed — fan-out will redeliver"),
                )
                .into_response();
            }
        }
    }

    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod frist_tests {
    use mako_fristen::antwort::operator_window;
    use time::{Date, Month, OffsetDateTime, Time};

    fn utc(y: i32, m: Month, d: u8, h: u8) -> OffsetDateTime {
        OffsetDateTime::new_utc(
            Date::from_calendar_date(y, m, d).expect("valid date"),
            Time::from_hms(h, 0, 0).expect("valid time"),
        )
    }

    /// Every PID a compiled role can answer must resolve to a *regulatory*
    /// window — an operating-convention fallback on a process this deployment
    /// actually runs means an unread Festlegung, not an acceptable default.
    #[test]
    fn every_answerable_pid_has_a_published_frist() {
        let received = utc(2026, Month::March, 2, 9);
        let unknown: Vec<u32> = super::answerable_pids()
            .into_iter()
            .filter(|p| !operator_window(*p, received).is_regulatory)
            .collect();
        assert!(
            unknown.is_empty(),
            "these PIDs are answered but have no published Antwortfrist: {unknown:?}"
        );
    }

    /// The headroom must never invert the window.
    #[test]
    fn the_queue_expires_before_the_deadline() {
        let received = utc(2026, Month::March, 2, 9);
        for pid in super::answerable_pids() {
            let w = operator_window(pid, received);
            assert!(w.expires_at < w.deadline, "PID {pid}");
            assert!(
                w.expires_at > received,
                "PID {pid} expires before it arrives"
            );
        }
    }

    /// A Friday Gas Anmeldung: four Werktage, not ten, and not 24 hours.
    #[test]
    fn a_gas_anmeldung_is_four_werktage() {
        let w = operator_window(44_001, utc(2026, Month::March, 2, 9));
        assert!(w.is_regulatory);
        assert_eq!(
            w.deadline.date(),
            Date::from_calendar_date(2026, Month::March, 6).expect("valid date")
        );
    }

    #[test]
    fn an_unknown_pid_still_expires() {
        let received = utc(2026, Month::March, 2, 9);
        let w = operator_window(99_999, received);
        assert!(!w.is_regulatory);
        assert!(w.expires_at > received);
    }
}
