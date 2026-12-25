//! Receives makod CloudEvents, verifies the configured signature and records
//! the delivery identity, market updates and subscriber publication in one transaction.
//! Duplicate deliveries return 202.

use crate::state::AppState;
use rust_decimal::Decimal;
use std::sync::Arc;

use crate::events::{InboundMakoEvent, MarketExtensions, MarktEvent};
use crate::pg::{PgNeLoRepository, PgTechnischeRessourceRepository, PgTrancheRepository};
use axum::{
    Extension,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use mako_service::ApiError;
use sqlx::PgPool;
use tracing::{debug, warn};

/// Without a key the receiver refuses every delivery.
#[derive(Clone, Debug)]
pub struct InboundWebhookSecret(pub Option<String>);

/// A signed fan-out must preserve the identity and provenance of its upstream invoice.
fn invoice_identity(event: &InboundMakoEvent) -> Result<(), ApiError> {
    let pid = event.data["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok());
    let actionable = |p| mako_markt::domain::invoice_receipt_pid(p) || p == 29_001;
    if event.ce_type != mako_events::mako::PROCESS_INITIATED
        || !pid.is_some_and(actionable) && !event.extensions.makopid.is_some_and(actionable)
    {
        return Ok(());
    }
    if crate::events::process_id(event).is_none()
        || event.extensions.makopid.is_some() && event.extensions.makopid != pid
    {
        return Err(ApiError::unprocessable(
            "invoice event requires its process UUID and matching PID",
        )
        .with_code("invoice_identity_invalid"));
    }
    Ok(())
}

/// Preserve the originating tenant, workflow and receipt when forwarding a REQOTE.
fn verify_request_receipt(event: &InboundMakoEvent, tenant: &str) -> Result<(), ApiError> {
    let pid = event.data["pid"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    let workflow = pid.and_then(mako_wim::request_workflow).or_else(|| {
        event
            .extensions
            .makopid
            .and_then(mako_wim::request_workflow)
    });
    let Some(workflow) = workflow.filter(|_| event.ce_type == mako_events::mako::PROCESS_INITIATED)
    else {
        return Ok(());
    };
    let engine_tenant = mako_engine::ids::TenantId::from_tenant(tenant);
    if event.source != mako_service::source("makod", &engine_tenant.to_string())
        || event.extensions.makopid != pid
        || event.extensions.makoworkflow.as_deref() != Some(workflow)
        || crate::events::process_id(event).is_none()
    {
        return Err(ApiError::unprocessable("invalid REQOTE receipt identity")
            .with_code("request_receipt_invalid"));
    }
    Ok(())
}

/// The Bestätigung einer Stornierung of each Sparte — its PID, the Codeliste
/// of its `E15` and the workflows that hold the withdrawn Anfrage (UTILMD AHB
/// Gas 1.2 Kap. 5.2; UTILMD AHB Strom 2.2 Kap. 9.6).
const STORNIERUNG_BESTAETIGT: &[(u32, &str, &[&str])] = &[
    (
        44_023,
        "G_0004",
        &["geli-gas-lf-anmeldung", "geli-gas-supplier-change"],
    ),
    (55_023, "S_0086", &["gpke-lf-anmeldung"]),
];

/// A confirmed withdrawal changes only the addressed supplier order.
fn withdrawal_identity(event: &InboundMakoEvent) -> Result<(), ApiError> {
    if event.ce_type != mako_events::mako::PROCESS_COMPLETED || event.data["outcome"] != "cancelled"
    {
        return Ok(());
    }
    let known = STORNIERUNG_BESTAETIGT
        .iter()
        .any(|(pid, codeliste, workflows)| {
            event.extensions.makopid == Some(*pid)
                && event.data["pid"] == *pid
                && event.data["codeliste"] == *codeliste
                && event
                    .extensions
                    .makoworkflow
                    .as_deref()
                    .is_some_and(|w| workflows.contains(&w))
        });
    if !known
        || event.data["accepted"] != true
        || event.data["antwortcode"] != "E15"
        || crate::events::process_id(event).is_none()
    {
        return Err(
            ApiError::unprocessable("invalid cancellation identity or decision")
                .with_code("assignment_receipt_invalid"),
        );
    }
    Ok(())
}

fn assignment_origin(event: &InboundMakoEvent) -> (uuid::Uuid, time::OffsetDateTime) {
    let id = uuid::Uuid::parse_str(&event.id).unwrap_or_else(|_| {
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("{}/{}", event.source, event.id).as_bytes(),
        )
    });
    (id, event.time)
}

/// Accept a makod notification on the configured inbound webhook.
///
/// Request body: CloudEvents 1.0 JSON (`application/cloudevents+json`).
/// Signature headers: `webhook-id`, `webhook-timestamp`, `webhook-signature`.
pub async fn ingest_event(
    State(state): State<Arc<AppState>>,
    Extension(secret): Extension<InboundWebhookSecret>,
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let signed_id = match mako_service::webhook::verify_configured_request(
        secret.0.as_deref(),
        &headers,
        &body,
    ) {
        Ok(id) => id,
        Err(err) => {
            warn!(%err, "event_ingest: refused");
            return mako_service::ApiError::from(err).into_response();
        }
    };
    let envelope = match mako_service::webhook::decode_event(&state.tenant, &body) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    if matches!(
        envelope["type"].as_str(),
        Some(
            mako_events::mako::PROCESS_INITIATED
                | mako_events::mako::PROCESS_COMPLETED
                | mako_events::mako::APERAK_REJECTED
                | mako_events::mako::ANTWORTFRIST_ABGELAUFEN
        )
    ) {
        if let Err(err) = mako_service::webhook::require_event_source(
            &envelope,
            &mako_service::cloudevent::engine_source(&state.tenant),
        ) {
            return err.into_response();
        }
        if let Err(err) = mako_service::webhook::event_pid(&envelope) {
            return err.into_response();
        }
    }
    let event: InboundMakoEvent = match serde_json::from_value(envelope) {
        Ok(e) => e,
        Err(err) => {
            warn!(%err, "event_ingest: failed to deserialize CloudEvent");
            return ApiError::bad_request(format!("body is not a CloudEvents 1.0 event: {err}"))
                .into_response();
        }
    };

    if let Err(err) = mako_service::webhook::require_event_id(&signed_id, &event.id) {
        return err.into_response();
    }
    if !event.has_valid_handling() {
        return ApiError::unprocessable("unknown or incomplete event handling metadata")
            .with_code("event_handling_invalid")
            .into_response();
    }
    // UTILMD AHB Strom 2.2 ch. 9.1.4 pp. 309–310: the reply carries the
    // counterparty's expected or recorded data. Only the NBA issues the change.
    if event.ce_type == mako_events::mako::PROCESS_COMPLETED
        && (event.extensions.makopid == Some(55_692) || event.data["pid"] == 55_692)
        && (event.data.get("stammdaten_patch").is_some_and(|patch| {
            !patch.is_null() && !patch.as_object().is_some_and(serde_json::Map::is_empty)
        }) || event.data.get("paket").is_some_and(|p| !p.is_null()))
    {
        return ApiError::unprocessable("a Paket-ID clearing reply cannot apply master data")
            .with_code("clearing_reply_has_patch")
            .into_response();
    }
    let switch_evidence = event.ce_type == mako_events::mako::MESSAGE_SENT
        && event.data["check_id"] == 55_010
        || event.ce_type == mako_events::mako::MESSAGE_RECEIVED
            && matches!(event.data["check_id"].as_u64(), Some(55_011 | 55_012))
        || event.ce_type == mako_events::mako::ABMELDEANFRAGE_BEANTWORTET
            && event.data["pid"] == 55_010
            && event.data["fristablauf"] == true;
    if switch_evidence
        && event.source
            != mako_service::source(
                "makod",
                &mako_engine::ids::TenantId::from_tenant(&state.tenant).to_string(),
            )
    {
        return ApiError::unauthorized(
            "NB switch evidence requires its authenticated makod source",
        )
        .with_code("switch_evidence_unverified")
        .into_response();
    }
    if let Err(error) = verify_request_receipt(&event, &state.tenant) {
        return error.into_response();
    }
    if let Err(error) = invoice_identity(&event) {
        return error.into_response();
    }
    if event.ce_type == mako_events::mako::PROCESS_INITIATED
        && (matches!(event.extensions.makopid, Some(55_168 | 44_168))
            || matches!(event.data["pid"].as_u64(), Some(55_168 | 44_168)))
        && (event.extensions.makopid.map(u64::from) != event.data["pid"].as_u64()
            || event.extensions.makoworkflow.as_deref() != Some("wim-device-change")
            || crate::events::process_id(&event).is_none())
    {
        return ApiError::unprocessable("invalid gMSB inquiry identity")
            .with_code("assignment_receipt_invalid")
            .into_response();
    }
    if let Err(error) = withdrawal_identity(&event) {
        return error.into_response();
    }
    if event.ce_type == mako_events::mako::PROCESS_COMPLETED
        && (event.extensions.makopid == Some(55_691)
            || event.data["pid"] == 55_691
            || event.data["objekt"] == "PAKET_ID"
                && event.extensions.makopid != Some(55_692)
                && event.data["pid"] != 55_692
            || event.data.get("paket").is_some_and(|p| !p.is_null()))
    {
        let change = match crate::pg::paket_assignment::verify(&event, &state.tenant) {
            Ok(change) => change,
            Err(error) => return error.into_response(),
        };
        let mut tx = match pool.begin().await {
            Ok(tx) => tx,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        // Retain a verification-key fingerprint, never the Standard Webhooks signing secret.
        use sha2::{Digest as _, Sha256};
        let key_id = format!(
            "sha256:{}",
            hex::encode(Sha256::digest(
                secret.0.as_deref().unwrap_or_default().as_bytes()
            ))
        );
        match crate::pg::paket_assignment::append(
            &mut tx,
            &state.tenant,
            &event,
            &change,
            &headers,
            &body,
            &key_id,
        )
        .await
        {
            Ok(false) => return StatusCode::ACCEPTED.into_response(),
            Err(error) => return error.into_response(),
            Ok(true) => {}
        }
        // Subscribers receive the dated changes. The signed interchange and audit
        // record are available through the tenant-scoped evidence read.
        let mut notification_event = event;
        if let Some(paket) = notification_event.data["paket"].as_object_mut() {
            paket.remove("origin");
        }
        let notification = crate::events::forward(notification_event, &state.tenant);
        if let Err(error) = crate::outbox::enqueue(&mut tx, &notification).await {
            return ApiError::internal(error).into_response();
        }
        if let Err(error) = tx.commit().await {
            return ApiError::internal(error).into_response();
        }
        return StatusCode::ACCEPTED.into_response();
    }
    let process_id_for_vs = crate::events::process_id(&event);
    if event.ce_type == mako_events::mako::PROCESS_COMPLETED
        && let Some(pid) = event.extensions.makopid.or_else(|| {
            event.data["pid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
        })
    {
        if supply_end_pid(pid)
            && (event.extensions.makopid.is_none()
                || supply_end(pid, &event.data, process_id_for_vs).is_none())
        {
            return ApiError::unprocessable("Lieferende requires matching PIDs, process, MaLo, supplier, date and positive verdict")
                .with_code("supply_end_invalid").into_response();
        }
        let confirmed = ANMELDUNG_BESTAETIGT_PIDS.contains(&pid);
        if (confirmed || ANMELDUNG_ABGELEHNT_PIDS.contains(&pid))
            && (event.extensions.makopid.is_none()
                || event.data["pid"] != pid
                || event.data["accepted"] != confirmed
                || event.data["outcome"] != if confirmed { "accepted" } else { "rejected" })
        {
            return ApiError::unprocessable("Anmeldung requires matching PIDs and verdict")
                .with_code("registration_verdict_invalid")
                .into_response();
        }
    }
    let assignment_event =
        event
            .extensions
            .makopid
            .is_some_and(|pid| match event.ce_type.as_str() {
                mako_events::mako::PROCESS_INITIATED => ANMELDUNG_PIDS.contains(&pid),
                mako_events::mako::PROCESS_COMPLETED => {
                    ANMELDUNG_BESTAETIGT_PIDS.contains(&pid)
                        || ANMELDUNG_ABGELEHNT_PIDS.contains(&pid)
                        || cancelled_registration(pid, &event.data)
                }
                _ => false,
            });
    if assignment_event && process_id_for_vs.is_none() {
        return ApiError::unprocessable("an Anmeldung event requires its process UUID in subject")
            .with_code("invalid_process_subject")
            .into_response();
    }
    debug!(
        event_id = %event.id,
        ce_type = %event.ce_type,
        "event_ingest: received"
    );

    // 3. One transaction for the whole ingest: idempotency marker, business
    //    derivation and the durable fan-out enqueue commit together or not at
    //    all.  A DB error must surface as 5xx so makod's durable webhook channel
    //    redelivers — only a genuine unique violation means "already processed".
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e)
                    .context(format!("event_ingest: begin for event {}", event.id)),
            )
            .into_response();
        }
    };

    // This endpoint has one configured peer. Its credential establishes sender
    // identity independently of the CloudEvent's source and survives key rotation.
    let sender = "makod";
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(&body);
    match sqlx::query(
        "INSERT INTO processed_events (tenant, sender, source, event_id, body_digest) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (tenant, sender, source, event_id) DO NOTHING",
    )
    .bind(&state.tenant)
    .bind(sender)
    .bind(&event.source)
    .bind(&event.id)
    .bind(digest.as_slice())
    .execute(&mut *tx)
    .await
    {
        Ok(result) if result.rows_affected() == 0 => {
            let accepted = sqlx::query_scalar::<_, bool>(
                "SELECT body_digest = $5 FROM processed_events
                 WHERE tenant = $1 AND sender = $2 AND source = $3 AND event_id = $4",
            )
            .bind(&state.tenant)
            .bind(sender)
            .bind(&event.source)
            .bind(&event.id)
            .bind(digest.as_slice())
            .fetch_one(&mut *tx)
            .await;
            match accepted {
                Ok(true) => {}
                Ok(false) => return ApiError::conflict("delivery identity has different bytes")
                    .with_code("event_delivery_conflict")
                    .into_response(),
                Err(error) => return ApiError::internal(error).into_response(),
            }
            debug!(event_id = %event.id, source = %event.source, "event_ingest: duplicate, skipping");
            return StatusCode::ACCEPTED.into_response();
        }
        Ok(_) => {}
        Err(e) => {
            return ApiError::internal(anyhow::Error::from(e).context(format!(
                "event_ingest: idempotency insert for event {}",
                event.id
            )))
            .into_response();
        }
    }

    if event.ce_type == mako_events::mako::PROCESS_INITIATED
        && event
            .extensions
            .makopid
            .is_some_and(|pid| matches!(pid, 55_001 | 55_077))
        && let (Some(process), Some(location), Some(supplier)) = (
            process_id_for_vs,
            event.data["malo_id"].as_str(),
            event.data["new_supplier"].as_str(),
        )
    {
        let pid = event.extensions.makopid.map(i64::from);
        let saved = sqlx::query(
            "INSERT INTO anmeldung_receipt (tenant, process_id, malo_id, lf_mp_id, received_at, application_hash)
             VALUES ($1, $2, $3, $4, $5, sha256(convert_to(jsonb_build_array($6::bigint, $7::jsonb)::text, 'UTF8')))
             ON CONFLICT (tenant, process_id) DO NOTHING",
        ).bind(&state.tenant).bind(process).bind(location).bind(supplier).bind(event.time)
            .bind(pid).bind(&event.data).execute(&mut *tx).await;
        match saved {
            Ok(row) if row.rows_affected() == 0 => {
                let identical = sqlx::query_scalar::<_, bool>(
                    "SELECT received_at = $3 AND application_hash = sha256(convert_to(jsonb_build_array($4::bigint, $5::jsonb)::text, 'UTF8'))
                     FROM anmeldung_receipt WHERE tenant = $1 AND process_id = $2",
                ).bind(&state.tenant).bind(process).bind(event.time).bind(pid).bind(&event.data)
                    .fetch_one(&mut *tx).await;
                return match identical {
                    Ok(true) => StatusCode::ACCEPTED.into_response(),
                    Ok(false) => ApiError::conflict(
                        "the originating supplier application has different receipt evidence",
                    )
                    .with_code("application_receipt_conflict")
                    .into_response(),
                    Err(e) => ApiError::internal(e).into_response(),
                };
            }
            Err(e) => return ApiError::internal(e).into_response(),
            Ok(_) => {}
        }
    }

    let mut resolved_receipt = false;
    if event.ce_type == mako_events::mako::PROCESS_COMPLETED
        && matches!(
            event.extensions.makopid,
            // 55023: the confirmed Stornierung of the Anmeldung settles its receipt too.
            Some(55_002 | 55_003 | 55_078 | 55_080 | 55_023)
        )
    {
        match sqlx::query("UPDATE anmeldung_receipt SET resolved = true WHERE tenant = $1 AND process_id = $2 AND malo_id = $3 AND lf_mp_id = $4 AND NOT resolved")
            .bind(&state.tenant).bind(process_id_for_vs).bind(event.data["malo_id"].as_str())
            .bind(event.data["new_supplier"].as_str()).execute(&mut *tx).await {
            Ok(row) => resolved_receipt = row.rows_affected() != 0,
            Err(e) => return ApiError::internal(e).into_response()
        }
    }

    let event_id_for_vs = event.id.clone();
    let pid_for_vs = event.extensions.makopid;
    // The deduplication marker, projections and fan-out commit together so makod can retry a failed apply.
    if let Err(e) = derive_msb_zuordnung(
        &mut tx,
        &state.tenant,
        &event.ce_type,
        pid_for_vs,
        &event.data,
        assignment_origin(&event),
    )
    .await
    {
        // A 500, never the MdmError's own status: makod redelivers only on 5xx.
        return ApiError::internal(anyhow::Error::from(e).context(format!(
            "event_ingest: MSB-Zuordnung derivation for event {event_id_for_vs} failed — rolling back"
        )))
        .into_response();
    }

    if let Err(e) = derive_zuordnungsermaechtigung(
        &mut tx,
        &state.tenant,
        &event.ce_type,
        pid_for_vs,
        &event.data,
    )
    .await
    {
        return ApiError::internal(anyhow::Error::from(e).context(format!(
            "event_ingest: Zuordnungsermächtigung for event {event_id_for_vs} failed — rolling back"
        )))
        .into_response();
    }

    let mut derived = match derive_supply_state(
        &mut tx,
        &state.tenant,
        &event.ce_type,
        pid_for_vs,
        &event.data,
        process_id_for_vs,
    )
    .await
    {
        Ok(evts) => evts,
        Err(e) => {
            // A 500, never the MdmError's own status: makod redelivers only on 5xx.
            return ApiError::internal(anyhow::Error::from(e).context(format!(
                "event_ingest: supply-state derivation for event {event_id_for_vs} failed — rolling back"
            )))
            .into_response();
        }
    };

    if derived.is_empty()
        && (resolved_receipt
            || event.ce_type == mako_events::mako::PROCESS_INITIATED && pid_for_vs == Some(55_077))
        && let (Some(process), Some(location)) = (process_id_for_vs, event.data["malo_id"].as_str())
        && let Ok(malo) = location.parse()
        && let Err(e) = crate::pg::PgVersorgungsStatusRepository::snapshot_unmeasured(
            &mut tx,
            &state.tenant,
            &malo,
            process,
        )
        .await
    {
        return ApiError::internal(e).into_response();
    }

    // GPKE Teil 4 / GeLi Gas Stammdatenänderung apply — object-generic, on the
    // same transaction. The workflow tags the ProcessCompleted with the
    // `objekt` marker; it is routed to the matching typed-column patch.
    // Non-MaLo object IDs (MeLo DE+31, NeLo EIC, Tranche) are not valid
    // MaLo-IDs, so this runs off the raw `malo_id` string. A failed apply rolls
    // the marker back: committed alone, it would answer makod's redelivery as a
    // duplicate and the change would never be applied.
    let mut stammdaten_events = Vec::new();
    if event.ce_type == mako_events::mako::PROCESS_COMPLETED
        && let Some(pid) = pid_for_vs
        && let Some(object_id) = event.data.get("malo_id").and_then(|v| v.as_str())
        && let Some(patch_val) = event.data.get("stammdaten_patch")
    {
        let objekt = event
            .data
            .get("objekt")
            .and_then(|v| v.as_str())
            .unwrap_or("MARKTLOKATION");
        match apply_object_stammdaten(
            &mut tx,
            &state.tenant,
            objekt,
            object_id,
            pid,
            &event,
            patch_val,
        )
        .await
        {
            Ok(evts) => stammdaten_events = evts,
            // A refusal is the change's own fault and final: makod
            // dead-letters a 4xx instead of redelivering it.
            Err(
                e @ (mako_markt::error::MdmError::Forbidden { .. }
                | mako_markt::error::MdmError::Unprocessable { .. }),
            ) => {
                warn!(event_id = %event_id_for_vs, error = %e, "event_ingest: Stammdatenänderung refused");
                return crate::handlers::mdm_error(e).into_response();
            }
            Err(e) => {
                return ApiError::internal(anyhow::Error::from(e).context(format!(
                    "event_ingest: Stammdatenänderung apply for event {event_id_for_vs} failed — rolling back"
                )))
                .into_response();
            }
        }
    }

    let markt_event = crate::events::forward(event, &state.tenant);
    for evt in derived.iter_mut().chain(&mut stammdaten_events) {
        evt.extensions
            .correlationid
            .clone_from(&markt_event.extensions.correlationid);
        evt.extensions
            .causationid
            .clone_from(&markt_event.extensions.causationid);
    }
    for evt in std::iter::once(&markt_event)
        .chain(&derived)
        .chain(&stammdaten_events)
    {
        if let Err(e) = crate::outbox::enqueue(&mut tx, evt).await {
            return ApiError::internal(anyhow::Error::from(e).context(format!(
                "event_ingest: durable enqueue for event {event_id_for_vs}"
            )))
            .into_response();
        }
    }

    if let Err(e) = tx.commit().await {
        return ApiError::internal(
            anyhow::Error::from(e)
                .context(format!("event_ingest: commit for event {event_id_for_vs}")),
        )
        .into_response();
    }

    StatusCode::ACCEPTED.into_response()
}

// ── VersorgungsStatus derivation ─────────────────────────────────────────────

/// Inbound Anmeldung PIDs that announce a future Lieferant.
///
/// **55077** „Anmeldung erz. MaLo" is the erzeugende-Marktlokation twin of
/// 55001 (Anwendungsübersicht 4.0 lfd. Nr. 20080, LFN → NB) and drives the
/// identical projection — an EEG-/KWKG-MaLo's supplier change is a supplier
/// change.
/// IFTSTA 21012 — the NB's „Statusmeldung (erfolgreich)".
///
/// The one message that makes a WiM MSB-Wechsel constitutive. WiM Strom Teil 1
/// Kap. 2.1.1: „… ordnet der NB den MSBN/gMSB der Messlokation … zu dem Tag
/// des vom MSBN/gMSB mitgeteilten Termins des erfolgreichen Abschlusses des
/// Gesamtvorgangs … mit dem Zeitpunkt 00:00 Uhr zu. Die Zuordnung des MSBA
/// endet entsprechend zu diesem Zeitpunkt."
///
/// The Anmeldebestätigung 55043 is explicitly *vorläufig*, so deriving the
/// assignment from it would move the Messlokation up to nine Werktage early —
/// and would move it at all in the case where the Gesamtvorgang later fails,
/// which the Festlegung answers by leaving the MSBA in place.
const ZUORDNUNG_ERFOLG_PID: u32 = 21_012;

/// Apply a completed WiM Zuordnung to the per-Messlokation MSB timeline.
///
/// Keyed on the **MeLo**: the Messstellenbetrieb is assigned per Messlokation,
/// while [`derive_supply_state`] works on the MaLo and returns early without
/// one. `valid_from` is the Zuordnungsbeginn the MSBN reported and the NB
/// confirmed — not the date the message arrived, and not the vorläufig
/// bestätigter Zuordnungsbeginn the Anmeldung asked for.
///
/// # Errors
///
/// Propagates any SQL failure so the whole ingest transaction rolls back and
/// `makod` redelivers.
pub async fn derive_msb_zuordnung(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    ce_type: &str,
    pid: Option<u32>,
    data: &serde_json::Value,
    origin: (uuid::Uuid, time::OffsetDateTime),
) -> Result<(), mako_markt::error::MdmError> {
    if ce_type != mako_events::mako::PROCESS_COMPLETED || pid != Some(ZUORDNUNG_ERFOLG_PID) {
        return Ok(());
    }
    let (Some(melo_id), Some(msb_mp_id)) = (
        data.get("melo_id").and_then(|v| v.as_str()),
        data.get("msb_mp_id")
            .or_else(|| data.get("new_msb"))
            .and_then(|v| v.as_str()),
    ) else {
        warn!(
            "event_ingest: IFTSTA {ZUORDNUNG_ERFOLG_PID} without melo_id/msb_mp_id — \
             no Zuordnung applied"
        );
        return Ok(());
    };
    let Some(valid_from) = data
        .get("zuordnungsbeginn")
        .and_then(|v| v.as_str())
        .and_then(parse_civil_date)
    else {
        // Without the date there is no day to assign from, and picking today
        // would silently disagree with the market by up to nine Werktage.
        warn!(
            %melo_id,
            "event_ingest: IFTSTA {ZUORDNUNG_ERFOLG_PID} without zuordnungsbeginn — \
             no Zuordnung applied"
        );
        return Ok(());
    };
    // `melo_msb_zuordnungen.melo_id` is a foreign key. An unknown Messlokation
    // would abort the whole ingest transaction, and `makod` would redeliver the
    // same event forever — so the missing master data is logged and the event
    // is acked instead of poisoning the queue.
    let melo_known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM melo WHERE melo_id = $1)")
            .bind(melo_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?;
    if !melo_known {
        warn!(
            %melo_id, %msb_mp_id,
            "event_ingest: IFTSTA {ZUORDNUNG_ERFOLG_PID} for an unknown Messlokation — \
             no Zuordnung applied; import the MeLo and replay"
        );
        return Ok(());
    }

    debug!(%melo_id, %msb_mp_id, %valid_from, "event_ingest: applying WiM MSB-Zuordnung");
    crate::pg::PgMeloMsbRepository::assign_msb_tx(
        conn,
        tenant,
        melo_id,
        msb_mp_id,
        valid_from,
        crate::pg::MsbDetails {
            source: Some(origin),
            ..Default::default()
        },
    )
    .await
}

/// UTILMD 55071 / 55072 — a BKV activates or deactivates a
/// Zuordnungsermächtigung at this NB (BK6-24-174 Anlage 3 Kap. 10.2 / 10.3).
const ZUORDNUNGSERMAECHTIGUNG_PIDS: &[u32] = &[55_071, 55_072];

/// Keep the Zuordnungsermächtigung a 55071 / 55072 carried — the Prüfgrundlage
/// processd reads for `E_0622` Prüfschritt 60.
///
/// The `mabis-zp-lifecycle` workflow queues the `ProcessCompleted` (payload of
/// `mako_mabis::zuordnungsermaechtigung_payload`) only for an Ermächtigung
/// whose (ZRT, BG, BK, LF) and day are all present, so a payload without them
/// breaks that contract: it is logged and acked rather than redelivered
/// forever.
///
/// # Errors
///
/// Propagates any SQL failure so the whole ingest transaction rolls back and
/// `makod` redelivers.
pub async fn derive_zuordnungsermaechtigung(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    ce_type: &str,
    pid: Option<u32>,
    data: &serde_json::Value,
) -> Result<(), mako_markt::error::MdmError> {
    let Some(pid) = pid.filter(|p| ZUORDNUNGSERMAECHTIGUNG_PIDS.contains(p)) else {
        return Ok(());
    };
    if ce_type != mako_events::mako::PROCESS_COMPLETED {
        return Ok(());
    }
    let text = |k: &str| {
        data.get(k)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
    };
    let (
        Some(bkv_mp_id),
        Some(lf_mp_id),
        Some(bilanzkreis),
        Some(bilanzierungsgebiet),
        Some(zeitreihentyp),
        Some(datum),
    ) = (
        text("bkv_mp_id"),
        text("lf_mp_id"),
        text("bilanzkreis"),
        text("bilanzierungsgebiet"),
        text("zeitreihentyp"),
        text("datum").and_then(parse_civil_date),
    )
    else {
        warn!(
            pid,
            "event_ingest: Zuordnungsermächtigung without its (ZRT, BG, BK, LF) or day — \
             nothing recorded"
        );
        return Ok(());
    };
    let key = crate::pg::zuordnungsermaechtigung::Schluessel {
        bkv_mp_id,
        lf_mp_id,
        bilanzkreis,
        bilanzierungsgebiet,
        zeitreihentyp,
    };
    if pid == 55_071 {
        debug!(%lf_mp_id, %bilanzkreis, %datum, "event_ingest: Zuordnungsermächtigung aktiviert");
        return crate::pg::zuordnungsermaechtigung::aktivieren(conn, tenant, key, datum).await;
    }
    let nachrichtendatum = text("nachrichtendatum").and_then(parse_civil_date);
    let ergebnis = crate::pg::zuordnungsermaechtigung::deaktivieren(
        conn,
        tenant,
        key,
        datum,
        nachrichtendatum,
    )
    .await?;
    if ergebnis == crate::pg::zuordnungsermaechtigung::Deaktivierung::NichtsAktiv {
        // MaBiS Kap. 10.3.1: „Die zu deaktivierende Zuordnungsermächtigung ist
        // noch aktiv" is the 55072's precondition; Kap. 10.3.2 Nr. 2 has the NB
        // clear a breach manually with the BKV.
        warn!(
            %bkv_mp_id, %lf_mp_id, %bilanzkreis, %bilanzierungsgebiet, %zeitreihentyp, %datum,
            "event_ingest: 55072 deactivates no active Zuordnungsermächtigung — clear with the BKV"
        );
    }
    Ok(())
}

const ANMELDUNG_PIDS: &[u32] = &[55_001, 55_077, 44_001];

fn cancelled_registration(pid: u32, data: &serde_json::Value) -> bool {
    STORNIERUNG_BESTAETIGT.iter().any(|(p, ..)| *p == pid)
        && data["outcome"] == "cancelled"
        && data["new_supplier"].is_string()
}

/// Outbound answers that confirm an Anmeldung — 55002 for 55001, **55078** for
/// 55077, 44002 for 44001.
const ANMELDUNG_BESTAETIGT_PIDS: &[u32] = &[55_002, 55_078, 44_002];

/// Outbound answers that reject one — 55003 for 55001, **55080** for 55077
/// (55079 is unassigned), 44003 for 44001.
const ANMELDUNG_ABGELEHNT_PIDS: &[u32] = &[55_003, 55_080, 44_003];

/// The § 38 Abs. 1 EnWG gap announcement: an interval of supply this
/// Marktlokation has no contract for.
///
/// One builder for both routes to it — a Lieferende with no successor covering
/// the days after it, and a Fall-b Anmeldung whose Altlieferant released earlier
/// than the Zuordnungsbeginn. They are the same fact about the same interval,
/// and `processd`'s EoG case log keys on the event rather than on how it arose.
///
/// `gap_until` is `None` only for an open-ended gap — no successor announced at
/// all. A Fall-b gap always closes, at the Zuordnungsbeginn the Bestätigung
/// confirms.
fn gap_detected(
    tenant: &str,
    malo_str: &str,
    nb_mp_id: &str,
    pid: u32,
    sparte: &str,
    gap_from: time::Date,
    gap_until: Option<time::Date>,
) -> MarktEvent {
    crate::events::typed_market_event(
        tenant,
        malo_str,
        &crate::events::records::SupplyGap {
            malo_id: malo_str.to_owned(),
            nb_mp_id: nb_mp_id.to_owned(),
            pid,
            sparte: sparte.to_owned(),
            gap_from: gap_from.to_string(),
            gap_until: gap_until.map(|d| d.to_string()),
        },
        MarketExtensions {
            marktmaloid: Some(malo_str.to_owned()),
            makopid: Some(pid),
            marktsparte: Some(sparte.to_owned()),
            ..Default::default()
        },
    )
    .expect("supply gap contains JSON scalars")
}

/// Whether a completion with `pid` ends a Lieferant's Zuordnung.
///
/// 55005 / 44005 confirm the Lieferant's own Abmeldung. The NB ends one of its
/// own accord with a 55007 (GPKE Teil 2 Kap. 2.5.2.2, S. 60–62): „Im Fall der
/// Zustimmung des LF beendet der NB die Zuordnung … zum Zuordnungsende" — the
/// 55008 — and „Antwortet der LF in Prozessschritt 2 nicht fristgerecht, beendet
/// der NB die Zuordnung" — the 55007 the NB sends `ohne_antwort`. A 55009 leaves
/// the LF zugeordnet, and a completion whose verdict is a refusal ends nothing.
/// The last day of supply an event's end date states.
///
/// makod names the day the supply ends at its Tagesbeginn, as the `DTM+93`
/// does; `lf_zuordnung.zuordnungsende` and `versorgungsstatus.lieferende` are
/// the last supplied day. Stored as it stands, the date supplies a day too
/// long and collides with a successor beginning that day.
fn letzter_liefertag(wire: &str) -> Option<time::Date> {
    let zum = mako_fristen::ende::EndeZum::new(parse_civil_date(wire)?);
    Some(zum.letzter_tag()?.tag())
}

fn supply_end_pid(pid: u32) -> bool {
    matches!(pid, 55005 | 44005 | 55008 | 55007)
}

fn supply_end(
    pid: u32,
    data: &serde_json::Value,
    process: Option<uuid::Uuid>,
) -> Option<(&str, time::Date, uuid::Uuid)> {
    if data["pid"] != pid
        || data["accepted"] != true
        || data["outcome"] != "accepted"
        || (pid == 55007 && data["ohne_antwort"] != true)
    {
        return None;
    }
    data["malo_id"]
        .as_str()?
        .parse::<mako_markt::domain::MaloId>()
        .ok()?;
    let supplier = data["old_supplier"].as_str()?;
    supplier
        .parse::<rubo4e::identifiers::MarktpartnerId>()
        .ok()?;
    Some((
        supplier,
        letzter_liefertag(data["process_date"].as_str()?)?,
        process.filter(|id| !id.is_nil())?,
    ))
}

/// The Netzbetreiber marktd already records for a Marktlokation: the supply
/// record's, else the grid topology's.
async fn recorded_nb(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    malo_id: &str,
) -> Result<Option<String>, mako_markt::error::MdmError> {
    sqlx::query_scalar(
        r"SELECT nb_mp_id FROM (
              SELECT nb_mp_id, 1 AS rang FROM versorgungsstatus
               WHERE malo_id = $1 AND tenant = $2
              UNION ALL
              SELECT nb_mp_id, 2 AS rang FROM malo_grid
               WHERE malo_id = $1 AND tenant = $2
          ) nb ORDER BY rang LIMIT 1",
    )
    .bind(malo_id)
    .bind(tenant)
    .fetch_optional(conn)
    .await
    .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))
}

/// Apply the supply-state transition an inbound makod CloudEvent implies, on the
/// caller's transaction.
///
/// Returns the `MarktEvent`s the transition produces; the caller enqueues them
/// on the same transaction. Every DB error propagates — the projection that
/// processd's automated LFA answers read must never silently diverge from the
/// acknowledged event.
///
/// Every transition emits `de.mako.markt.versorgung.changed` carrying the resulting
/// state, plus the specific trigger event where one exists
/// (`versorgung.gap-detected`, `versorgung.eog-begonnen`). Subscribers track the
/// supply lifecycle from that one event type, so no transition may be silent.
///
/// # Errors
///
/// Any DB failure; the caller must roll the ingest transaction back.
pub async fn derive_supply_state(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    ce_type: &str,
    pid: Option<u32>,
    data: &serde_json::Value,
    process_id: Option<uuid::Uuid>,
) -> Result<Vec<MarktEvent>, mako_markt::error::MdmError> {
    use crate::pg::{PgMaloRepository, PgVersorgungsStatusRepository as Vs};

    let is_initiated = ce_type == mako_events::mako::PROCESS_INITIATED;
    let is_completed = ce_type == mako_events::mako::PROCESS_COMPLETED;

    let (Some(pid), Some(malo_str)) = (pid, data.get("malo_id").and_then(|v| v.as_str())) else {
        return Ok(Vec::new());
    };
    let existing_tranche =
        is_initiated && pid == 55_077 && data["transaktionsgrund_ergaenzung"] == "ZW1";
    let resolved_tranche = if existing_tranche
        && let Some(day) = data["process_date"].as_str().and_then(parse_civil_date)
    {
        Vs::tranche_assignment_on(conn, tenant, malo_str, day).await?
    } else {
        None
    };
    if existing_tranche && resolved_tranche.is_none() {
        return Ok(Vec::new());
    }
    let confirmed_parent: Option<String> = if is_completed && matches!(pid, 55_078 | 55_080) {
        sqlx::query_scalar("SELECT malo_id FROM lf_zuordnung WHERE tenant = $1 AND process_id = $2 AND tranche_id = $3 AND lf_mp_id = $4")
            .bind(tenant).bind(process_id).bind(malo_str).bind(data["new_supplier"].as_str()).fetch_optional(&mut *conn).await
            .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?
    } else {
        None
    };
    let location = resolved_tranche
        .as_ref()
        .map(|(parent, _)| parent.as_str())
        .or(confirmed_parent.as_deref())
        .unwrap_or(malo_str);
    let Ok(malo_id) = location.parse::<mako_markt::domain::MaloId>() else {
        return Ok(Vec::new());
    };
    // The Netzbetreiber the supply record names: the event's, else the one
    // already on record for the Marktlokation. Never the tenant — that is an
    // isolation key, and `end_supply_tx`/`begin_eog_supply_tx` overwrite the
    // row's NB with whatever is passed. With neither, the transitions that
    // write the NB are skipped and named in the log.
    let nb_mp_id = match data
        .get("nb_mp_id")
        .or_else(|| data.get("grid_operator"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(nb) => Some(nb.to_owned()),
        None => recorded_nb(conn, tenant, malo_id.as_ref()).await?,
    };
    let ohne_nb = |was: &str| {
        warn!(
            malo_id = %malo_str, pid,
            "event_ingest: {was} skipped — the event names no Netzbetreiber and marktd records \
             none for this Marktlokation (versorgungsstatus, malo_grid)"
        );
    };
    // The Sparte is carried by the PID itself: GPKE Strom processes are 55xxx,
    // the GeLi Gas twins 44xxx. Subscribers filter on it and processd keys its
    // EoG case log on it, so it goes on every event this function emits.
    let sparte = sparte_of_pid(pid);
    let mut events = Vec::new();

    // Set by every branch that actually wrote a new state, so the
    // `versorgung.changed` announcement below is emitted exactly when one happened.
    let mut transitioned = false;

    if is_initiated && ANMELDUNG_PIDS.contains(&pid) {
        // NB received Lieferbeginn Anfrage — record the pending transition.
        let lf_mp_id_next = data.get("new_supplier").and_then(|v| v.as_str());
        if lf_mp_id_next.is_some() && nb_mp_id.is_none() {
            ohne_nb("announced Lieferbeginn");
        }
        // GPKE 55077 distinguishes the whole MaLo (ZW0) from a Tranche (ZW1/ZW2).
        // processd still receives the Anmeldung for review when its percentage is unresolved.
        let share = if pid == 55_077 {
            match data
                .get("transaktionsgrund_ergaenzung")
                .and_then(|v| v.as_str())
            {
                Some("ZW0") => Some(Decimal::ONE_HUNDRED),
                Some("ZW1") => resolved_tranche.as_ref().map(|(_, share)| *share),
                Some("ZW2") => data
                    .get("tranchengroesse_prozent")
                    .and_then(serde_json::Value::as_str)
                    .and_then(edi_energy::utilmd_codes::prozent_hundertstel)
                    .map(|share| Decimal::new(i64::from(share), 2)),
                _ => None,
            }
        } else {
            Some(Decimal::ONE_HUNDRED)
        };
        if share.is_none() {
            sqlx::query("UPDATE anmeldung_receipt SET unmeasured = true WHERE tenant = $1 AND process_id = $2 AND malo_id = $3 AND lf_mp_id = $4")
                .bind(tenant).bind(process_id).bind(malo_str).bind(lf_mp_id_next).execute(&mut *conn).await
                .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?;
            warn!(pid, ?process_id, malo_id = %malo_str, "Anmeldung has no resolved percentage for supply projection");
        }
        if let (Some(lf_mp_id_next), Some(nb_mp_id), Some(prozent)) =
            (lf_mp_id_next, nb_mp_id.as_deref(), share)
        {
            let lf_next_lieferbeginn = data
                .get("process_date")
                .and_then(|v| v.as_str())
                .and_then(parse_civil_date);
            let last_day = data
                .get("fixed_term")
                .filter(|term| !term.is_null())
                .map(|term| {
                    let end = term["end"].as_str().and_then(parse_civil_date);
                    if !matches!(pid, 44_001 | 55_001)
                        || !matches!(term["reason"].as_str(), Some("E01" | "E03"))
                    {
                        return Err(mako_markt::error::MdmError::Unprocessable {
                            reason: "invalid fixed supply term".into(),
                        });
                    }
                    end.zip(lf_next_lieferbeginn)
                        .filter(|(end, start)| end > start)
                        .and_then(|(end, _)| end.previous_day())
                        .ok_or_else(|| mako_markt::error::MdmError::Unprocessable {
                            reason: "the fixed supply term must end after its start".into(),
                        })
                })
                .transpose()?;
            let tranche_id = if existing_tranche {
                Some(malo_str)
            } else {
                data.get("tranche_id").and_then(|v| v.as_str())
            };
            transitioned = Vs::announce_lf_next_tx(
                conn,
                &malo_id,
                tenant,
                lf_mp_id_next,
                lf_next_lieferbeginn,
                last_day,
                prozent,
                tranche_id,
                nb_mp_id,
                process_id,
            )
            .await?;
        }

        // L1/N1: patch malo.bilanzierungsmethode + malo.fallgruppe from the
        // ProcessInitiated payload — populated by the makod GPKE/GeLi Gas
        // adapter from UTILMD TM+EM / TM+Z10 segments.
        let bilanzierungsmethode = data.get("bilanzierungsmethode").and_then(|v| v.as_str());
        let fallgruppe = data.get("fallgruppe").and_then(|v| v.as_str());
        PgMaloRepository::patch_typenmerkmal_tx(conn, &malo_id, bilanzierungsmethode, fallgruppe)
            .await?;
    } else if is_completed && ANMELDUNG_BESTAETIGT_PIDS.contains(&pid) {
        let confirmed = data.get("new_supplier").and_then(|v| v.as_str());
        if pid == 55_078 || data.get("confirmed_tranche").is_some() {
            let mismatch = || mako_markt::error::MdmError::Unprocessable {
                reason: "the confirmed Tranche differs from the original pending assignment".into(),
            };
            let facts = if let Some(tranche) = data.get("confirmed_tranche") {
                if pid != 55_078
                    || tranche["basis"] != "ZD1"
                    || tranche["parent"].as_str() != Some(location)
                {
                    return Err(mismatch());
                }
                let percentage = tranche["percentage"]
                    .as_str()
                    .and_then(edi_energy::utilmd_codes::prozent_hundertstel)
                    .map(|p| Decimal::new(i64::from(p), 2))
                    .ok_or_else(mismatch)?;
                Some((tranche["id"].as_str().ok_or_else(mismatch)?, percentage))
            } else {
                None
            };
            if !Vs::verify_tranche_tx(conn, &malo_id, tenant, process_id, confirmed, facts).await? {
                return Err(mismatch());
            }
        }
        let fall_b = data
            .get("lfa_lieferende")
            .and_then(|v| v.as_str())
            .and_then(letzter_liefertag);
        let displaced: Vec<crate::pg::versorgung::DisplacedSupplier> = data
            .get("displaced_assignments")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|e| mako_markt::error::MdmError::Unprocessable {
                reason: e.to_string(),
            })?
            .unwrap_or_default();
        transitioned = Vs::confirm_supply_tx(
            conn, &malo_id, tenant, confirmed, process_id, fall_b, &displaced,
        )
        .await?;
        if !transitioned {
            debug!(malo_id = %malo_str, pid, ?process_id, "no pending assignment for this confirmation");
            return Ok(events);
        }

        // **Fall b** — the Altlieferant answered the Abmeldeanfrage with its own,
        // *earlier* Lieferendedatum (`E_0624` `A34`). The confirmation stands at
        // the Zuordnungsbeginn the LFN asked for, so the days in between are
        // supplied by nobody — the same uncovered interval a Lieferende leaves,
        // reached by a different route, and § 38 Abs. 1 EnWG attaches to it the
        // same way. This is the only place that can see it: the LFA's answer
        // states one end and the Anmeldung the other, and no single message
        // carries both.
        let zuordnungsbeginn = data
            .get("process_date")
            .and_then(|v| v.as_str())
            .and_then(parse_civil_date);
        if let (Some(ende), Some(beginn)) = (fall_b, zuordnungsbeginn)
            && let Some(gap_from) = ende.next_day()
            && gap_from < beginn
        {
            let Some(nb_mp_id) = nb_mp_id.as_deref() else {
                ohne_nb("§ 38 gap announcement (Fall b)");
                return Ok(events);
            };
            events.push(gap_detected(
                tenant,
                malo_str,
                nb_mp_id,
                pid,
                sparte,
                gap_from,
                Some(beginn),
            ));
        }
    } else if is_completed && supply_end_pid(pid) {
        let (old_supplier, lieferende, origin) =
            supply_end(pid, data, process_id).ok_or_else(|| {
                mako_markt::error::MdmError::Unprocessable {
                    reason: "invalid Lieferende evidence".into(),
                }
            })?;
        let Some(nb_mp_id) = nb_mp_id.as_deref() else {
            ohne_nb("Lieferende");
            return Ok(events);
        };
        // `false` when this ending is already recorded — a deployment that is
        // NB and LF at once confirms it from both sides' processes, and the
        // § 38 gap is announced once.
        transitioned = Vs::end_supply_tx(
            conn,
            &malo_id,
            tenant,
            old_supplier,
            nb_mp_id,
            lieferende,
            origin,
        )
        .await?;
        if !transitioned {
            return Ok(events);
        }

        // `still_supplied` is the Tranchen guard: on a tranchierte
        // Marktlokation one LFA leaving does not leave the Marktlokation
        // uncovered, and opening a §38 Ersatzversorgung against a
        // Marktlokation that still has suppliers would be worse than missing
        // one. `next_beginn` is the **earliest** announced Zuordnungsbeginn,
        // because the gap ends when the first successor starts.
        let row: Option<(bool, bool, Option<time::Date>, Option<time::Date>, String)> =
            sqlx::query_as(
                r#"SELECT
                       EXISTS (SELECT 1 FROM lf_zuordnung z
                               WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                                 AND z.status <> 'Angekuendigt'
                                 AND (z.zuordnungsbeginn IS NULL OR z.zuordnungsbeginn <= v.lieferende + 1)
                                 AND (z.zuordnungsende IS NULL OR z.zuordnungsende >= v.lieferende + 1)) AS still_supplied,
                       EXISTS (SELECT 1 FROM lf_zuordnung z
                               WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                                 AND (z.status = 'Angekuendigt' OR z.zuordnungsbeginn > v.lieferende)) AS has_next,
                       (SELECT min(z.zuordnungsbeginn) FROM lf_zuordnung z
                        WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                          AND (z.status = 'Angekuendigt' OR z.zuordnungsbeginn > v.lieferende)) AS next_beginn,
                       v.lieferende, v.nb_mp_id
                   FROM versorgungsstatus v
                   WHERE v.malo_id = $1 AND v.tenant = $2"#,
            )
            .bind(malo_id.as_ref())
            .bind(tenant)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?;

        // A supply gap is an uncovered *interval*, not merely "no successor at
        // all": an announced Lieferbeginn later than the day after the Lieferende
        // leaves the MaLo unversorgt in between, and §38 Abs. 1 EnWG attaches to
        // that interval exactly as it does to an open-ended gap.
        let gap = row
            .as_ref()
            .filter(|(still_supplied, ..)| !still_supplied)
            .and_then(|(_, has_next, next_beginn, ende, nb)| {
                let ende = (*ende)?;
                let gap_from = ende.next_day()?;
                match (has_next, next_beginn) {
                    (false, _) => Some((gap_from, None, nb.clone())),
                    (true, Some(beginn)) if *beginn > gap_from => {
                        Some((gap_from, Some(*beginn), nb.clone()))
                    }
                    // A successor announced without a date cannot be shown to
                    // leave a gap; the 55002 confirmation settles it either way.
                    (true, _) => None,
                }
            });

        if let Some((gap_from, gap_until, row_nb_mp_id)) = gap {
            events.push(gap_detected(
                tenant,
                malo_str,
                &row_nb_mp_id,
                pid,
                sparte,
                gap_from,
                gap_until,
            ));
        }
    } else if is_completed && matches!(pid, 55013 | 44013) {
        // Anmeldung/Zuordnung EOG completed — the E/G is now the supplier of
        // record (GPKE Teil 2 Kap. 2.3, §36/§38 EnWG).
        let gv_mp_id = data.get("new_supplier").and_then(|v| v.as_str());
        let eog_status = match data.get("eog_art").and_then(|v| v.as_str()) {
            Some("GRUNDVERSORGUNG") => Some(mako_markt::repository::LieferStatus::Grundversorgung),
            // Default: §38 Abs. 1 EnWG applies ipso iure.
            None | Some("ERSATZVERSORGUNG") => {
                Some(mako_markt::repository::LieferStatus::Ersatzversorgung)
            }
            // Vertragliche Ersatzbelieferung (ZE3) — which is also how the
            // §38a Übergangsversorgung arrives, marked by the Transaktionsgrund
            // ZZD rather than by a Versorgungsart of its own — is a contract
            // regime outside the statutory fallback states, so the operator
            // records it via the REST upsert.
            Some(other) => {
                warn!(
                    malo_id = %malo_str,
                    eog_art = other,
                    "event_ingest: EoG completion with non-statutory \
                     Versorgungsart — no automatic status transition"
                );
                None
            }
        };
        let eog_seit = data
            .get("process_date")
            .and_then(|v| v.as_str())
            .and_then(parse_civil_date);

        let Some(nb_mp_id) = nb_mp_id.as_deref() else {
            ohne_nb("EoG Zuordnung");
            return Ok(events);
        };
        let (Some(gv), Some(status)) = (gv_mp_id, eog_status) else {
            warn!(
                malo_id = %malo_str,
                pid,
                "event_ingest: EoG completion without new_supplier — skipped"
            );
            return Ok(events);
        };

        // Resolve the Bilanzkreis: the E/G's own BK from the completion payload
        // when present, else the NB's pre-deposited default BK (GPKE Teil 4
        // „Übermittlung von Informationen") — consumed when the E/G answered
        // late (`ohne_antwort`). A lookup error is fatal: emitting
        // `bilanzkreis: null` would be indistinguishable from "none deposited".
        let bilanzkreis: Option<String> = match data.get("bilanzkreis").and_then(|v| v.as_str()) {
            Some(bk) => Some(bk.to_owned()),
            None => sqlx::query_scalar::<_, Option<String>>(
                r"SELECT default_bilanzkreis FROM grundversorger
                  WHERE tenant = $1 AND nb_mp_id = $2 AND sparte = $3",
            )
            .bind(tenant)
            .bind(nb_mp_id)
            .bind(sparte)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?
            .flatten(),
        };

        Vs::begin_eog_supply_tx(
            conn, &malo_id, tenant, gv, nb_mp_id, status, eog_seit, process_id,
        )
        .await?;

        transitioned = true;
        let haushaltskunde: Option<bool> = data
            .get("haushaltskunde")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|e| mako_markt::error::MdmError::Unprocessable {
                reason: format!("invalid EoG household flag: {e}"),
            })?
            .flatten();
        events.push(
            crate::events::typed_market_event(
                tenant,
                malo_str,
                &crate::events::records::EogStarted {
                    malo_id: malo_str,
                    gv_mp_id: gv,
                    nb_mp_id,
                    sparte,
                    eog_art: status.to_string(),
                    eog_seit: eog_seit.map(|d| d.to_string()),
                    bilanzkreis,
                    haushaltskunde,
                },
                MarketExtensions {
                    marktmaloid: Some(malo_str.to_owned()),
                    makopid: Some(pid),
                    marktsparte: Some(sparte.to_owned()),
                    ..Default::default()
                },
            )
            .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?,
        );
    } else if is_completed
        && (ANMELDUNG_ABGELEHNT_PIDS.contains(&pid) || cancelled_registration(pid, data))
    {
        let refused = data.get("new_supplier").and_then(|v| v.as_str());
        transitioned = Vs::clear_lf_next_tx(conn, &malo_id, tenant, refused, process_id).await?;
    }

    if transitioned {
        events.push(versorgung_changed(conn, tenant, &malo_id, location, sparte, pid).await?);
    }

    Ok(events)
}

/// The Sparte a GPKE / GeLi Gas Prüfidentifikator belongs to.
///
/// The two process families are numbered disjointly — GPKE Strom in the 55xxx
/// band, its GeLi Gas twin in 44xxx — so the PID alone decides it.
const fn sparte_of_pid(pid: u32) -> &'static str {
    if pid >= 44_000 && pid < 45_000 {
        "GAS"
    } else {
        "STROM"
    }
}

/// Build `de.mako.markt.versorgung.changed` from the state the transition left behind.
///
/// Read back rather than reconstructed: the transitions are `ON CONFLICT` upserts
/// whose result depends on the prior row, so only the row itself describes the
/// state that actually resulted.
async fn versorgung_changed(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    malo_id: &mako_markt::domain::MaloId,
    malo_str: &str,
    sparte: &str,
    pid: u32,
) -> Result<MarktEvent, mako_markt::error::MdmError> {
    // The assignment list travels whole: a subscriber cannot reconstruct a
    // tranchierte Marktlokation from a scalar „the Lieferant", and the two
    // derived fields below are absent exactly when it is one.
    use crate::events::records::{SupplyAssignment, SupplyChanged};
    #[expect(
        clippy::type_complexity,
        reason = "the type is spelled once, where it is used"
    )]
    let row: Option<(
        String,
        sqlx::types::Json<Vec<SupplyAssignment>>,
        Option<time::Date>,
        Option<time::Date>,
        i64,
    )> = sqlx::query_as(
        "SELECT v.lieferstatus,
                COALESCE((
                    SELECT jsonb_agg(jsonb_build_object(
                               'lf_mp_id',         z.lf_mp_id,
                               'prozent',          z.prozent::text,
                               'tranche_id',       z.tranche_id,
                               'status',           z.status,
                               'zuordnungsbeginn', to_char(z.zuordnungsbeginn, 'YYYY-MM-DD'),
                               'zuordnungsende',   to_char(z.zuordnungsende, 'YYYY-MM-DD'),
                               'process_id',       z.process_id
                           ) ORDER BY z.status, z.lf_mp_id, z.tranche_id, z.process_id, z.id)
                    FROM lf_zuordnung z
                    WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                ), '[]'::jsonb) AS zuordnungen,
                v.lieferende, v.eog_seit, v.version
           FROM versorgungsstatus v
          WHERE v.malo_id = $1 AND v.tenant = $2",
    )
    .bind(malo_id.as_ref())
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))?;

    let payload = match row {
        None => SupplyChanged::Unassigned {
            malo_id: malo_str,
            sparte,
            pid,
        },
        Some((lieferstatus, sqlx::types::Json(zuordnungen), lieferende, eog_seit, version)) => {
            // A scalar supplier is meaningful only for a single assignment.
            let only = |status: &str| {
                let mut matching = zuordnungen.iter().filter(|z| z.status == status);
                let first = matching.next()?;
                matching.next().is_none().then_some(first)
            };
            let active = only("Aktiv");
            let announced = only("Angekuendigt");
            SupplyChanged::Assigned {
                malo_id: malo_str,
                sparte,
                pid,
                lieferstatus,
                version,
                lf_mp_id: active.map(|z| z.lf_mp_id.clone()),
                lf_mp_id_next: announced.map(|z| z.lf_mp_id.clone()),
                lf_next_lieferbeginn: announced.and_then(|z| z.zuordnungsbeginn.clone()),
                lieferbeginn: active.and_then(|z| z.zuordnungsbeginn.clone()),
                zuordnungen,
                lieferende: lieferende.map(|d| d.to_string()),
                eog_seit: eog_seit.map(|d| d.to_string()),
            }
        }
    };
    crate::events::typed_market_event(
        tenant,
        malo_str,
        &payload,
        MarketExtensions {
            marktmaloid: Some(malo_str.to_owned()),
            makopid: Some(pid),
            marktsparte: Some(sparte.to_owned()),
            ..Default::default()
        },
    )
    .map_err(|e| mako_markt::error::MdmError::Internal(e.to_string()))
}

/// Parse a civil date from either ISO extended (`YYYY-MM-DD`) or the EDIFACT
/// DTM basic form (`YYYYMMDD`).
fn parse_civil_date(s: &str) -> Option<time::Date> {
    if let Ok(d) = time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT) {
        return Some(d);
    }
    let fmt = time::macros::format_description!("[year][month][day]");
    time::Date::parse(s, &fmt).ok()
}

/// Apply a GPKE Teil 4 / GeLi Gas Stammdatenänderung to the typed columns of the
/// target master-data object, dispatching by the `objekt` marker, **on the
/// ingest's transaction**. Returns the stammdaten-changed CloudEvents to
/// enqueue beside it.
///
/// Object-generic counterpart of the MaLo-only path: the workflow tags the
/// `ProcessCompleted` with `objekt` (`MARKTLOKATION`, `MESSLOKATION`,
/// `NETZLOKATION`, `TRANCHE`, `TECHNISCHE_RESSOURCE`, `STEUERBARE_RESSOURCE`,
/// `LOKATIONSBUENDEL`) and the object's own location id, and we route to that
/// object's write.
///
/// A sender marktd does not record in the PID's sending role for that object
/// on each day the change takes effect is refused [`MdmError::Forbidden`] — which includes
/// an object marktd does not hold, since no role is recorded for it. An
/// invalid id or an empty patch is a no-op; a database failure is returned,
/// so the caller rolls the idempotency marker back and makod redelivers.
async fn apply_object_stammdaten(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    objekt: &str,
    object_id: &str,
    pid: u32,
    market_event: &InboundMakoEvent,
    patch_val: &serde_json::Value,
) -> Result<Vec<MarktEvent>, mako_markt::error::MdmError> {
    use crate::pg::{
        MsbDetails, PgLokationsbuendelRepository, PgMaloRepository, PgMeloMsbRepository,
        PgMeloRepository, PgSteuerbareRessourceRepository,
    };
    use mako_markt::repository::{
        MaloStammdatenPatch, MeloStammdatenPatch, NeloStammdatenPatch,
        SteuerbareRessourceStammdatenPatch, TechnischeRessourceStammdatenPatch,
        TrancheStammdatenPatch,
    };

    let aenderungsdatum = market_event
        .data
        .get("aenderungsdatum")
        .and_then(serde_json::Value::as_str);
    let event = |is_malo: bool| {
        use crate::events::records::{MaloMasterDataChanged, MasterDataChanged};
        use mako_markt::error::MdmError;

        let patch =
            serde_json::from_value(patch_val.clone()).map_err(|e| MdmError::Unprocessable {
                reason: format!("invalid {objekt} change: {e}"),
            })?;
        let data = MasterDataChanged {
            object_id,
            objekt,
            pid,
            patch,
        };
        let extensions = MarketExtensions {
            marktmaloid: is_malo.then(|| object_id.to_owned()),
            makopid: Some(pid),
            ..Default::default()
        };
        if is_malo {
            crate::events::typed_market_event(
                tenant,
                object_id,
                &MaloMasterDataChanged(data),
                extensions,
            )
        } else {
            crate::events::typed_market_event(tenant, object_id, &data, extensions)
        }
        .map_err(|e| MdmError::Internal(e.to_string()))
    };
    let changed = |applied: bool, what: &str| {
        if !applied {
            debug!(
                object_id,
                pid, what, "event_ingest: Stammdatenänderung for an unknown object — no-op"
            );
        }
        applied
    };
    let mut out = Vec::new();
    // Nothing to write — a Paket change carries its operations, authorised
    // by their signed receipt, beside an empty patch.
    if patch_val.as_object().is_none_or(serde_json::Map::is_empty) {
        return Ok(out);
    }

    // Only the Verantwortlicher changes an object: the sender must hold the
    // role the Anwendungsübersicht der Prüfidentifikatoren names as the PID's
    // „Kommunikation von", for that object, on every day the change takes
    // effect — the Änderungsdatum, or each Zeitraum's begin of a bündel, whose
    // 55173 / 55175 carries no `DTM+157`.
    let unprocessable = |reason: String| mako_markt::error::MdmError::Unprocessable { reason };
    let buendel = if objekt == "LOKATIONSBUENDEL" {
        let aenderung: mako_markt::lokationsbuendel::BuendelAenderung =
            serde_json::from_value(patch_val["lokationsbuendel"].clone())
                .map_err(|e| unprocessable(format!("invalid Lokationsbündelstruktur: {e}")))?;
        Some(aenderung)
    } else {
        None
    };
    let tage: Vec<time::Date> = match &buendel {
        Some(aenderung) => aenderung.zeitraeume.iter().map(|z| z.ab).collect(),
        None => aenderungsdatum
            .and_then(parse_civil_date)
            .into_iter()
            .collect(),
    };
    if tage.is_empty() {
        return Err(unprocessable(
            "a Stammdatenänderung needs the day it takes effect".into(),
        ));
    }
    let sender = market_event.data["sender"].as_str().unwrap_or_default();
    let rollen = edi_energy::kommunikation::sendende_parteien(pid).unwrap_or_default();
    for tag in tage {
        let mut zustaendig = false;
        for partei in &rollen {
            if let edi_energy::kommunikation::Partei::Rolle(rolle) = *partei
                && crate::pg::zustaendigkeit::ist_zustaendig_tx(
                    conn, tenant, objekt, object_id, rolle, sender, tag,
                )
                .await?
            {
                zustaendig = true;
                break;
            }
        }
        if !zustaendig {
            return Err(mako_markt::error::MdmError::Forbidden {
                reason: "the sender holds no role marktd records for this object that may send this PID",
            });
        }
    }

    match objekt {
        // The Paket-ID change is carried on the MaLo (LOC+Z16).
        "MARKTLOKATION" => {
            let Ok(malo_id) = object_id.parse::<mako_markt::domain::MaloId>() else {
                debug!(
                    object_id,
                    "event_ingest: Stammdatenänderung with invalid MaLo-ID — skipped"
                );
                return Ok(out);
            };
            let patch: MaloStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if !patch.is_empty()
                && changed(
                    PgMaloRepository::patch_stammdaten_tx(conn, &malo_id, &patch).await?,
                    "MaLo",
                )
            {
                out.push(event(true)?);
            }
        }
        "MESSLOKATION" => {
            let Ok(melo_id) = object_id.parse::<mako_markt::domain::MeloId>() else {
                debug!(
                    object_id,
                    "event_ingest: Stammdatenänderung with invalid MeLo-ID — skipped"
                );
                return Ok(out);
            };
            // The real MeLo Änderungsmeldung payload is the MSB-Zuordnung
            // (zugeordneter Messstellenbetreiber); record it on the dated
            // `melo_msb_zuordnungen` timeline effective the Änderungsdatum.
            if let Some(msb) = patch_val.get("zugeordneter_msb").and_then(|v| v.as_str())
                && let Some(valid_from) = aenderungsdatum.and_then(parse_civil_date)
            {
                PgMeloMsbRepository::assign_msb_tx(
                    conn,
                    tenant,
                    object_id,
                    msb,
                    valid_from,
                    MsbDetails {
                        source: Some(assignment_origin(market_event)),
                        ..Default::default()
                    },
                )
                .await?;
                out.push(event(false)?);
            }
            // Defensive typed-column patch (Netzebene/Regelzone are not carried by
            // the MeLo Änderungsmeldung today, so this is a rarely-firing no-op).
            let patch: MeloStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if !patch.is_empty()
                && changed(
                    PgMeloRepository::patch_stammdaten_tx(conn, &melo_id, &patch).await?,
                    "MeLo",
                )
            {
                out.push(event(false)?);
            }
        }
        "NETZLOKATION" => {
            let patch: NeloStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if !patch.is_empty()
                && changed(
                    PgNeLoRepository::patch_stammdaten_tx(conn, object_id, tenant, &patch).await?,
                    "NeLo",
                )
            {
                out.push(event(false)?);
            }
        }
        "TRANCHE" => {
            let patch: TrancheStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if !patch.is_empty()
                && changed(
                    PgTrancheRepository::patch_stammdaten_tx(conn, object_id, tenant, &patch)
                        .await?,
                    "Tranche",
                )
            {
                out.push(event(false)?);
            }
        }
        "TECHNISCHE_RESSOURCE" => {
            let patch: TechnischeRessourceStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if !patch.is_empty()
                && changed(
                    PgTechnischeRessourceRepository::patch_stammdaten_tx(
                        conn, object_id, tenant, &patch,
                    )
                    .await?,
                    "TR",
                )
            {
                out.push(event(false)?);
            }
        }
        "STEUERBARE_RESSOURCE" => {
            let patch: SteuerbareRessourceStammdatenPatch =
                serde_json::from_value(patch_val.clone()).unwrap_or_default();
            if let Some(kp) = patch.konfigurationsprodukte
                && changed(
                    PgSteuerbareRessourceRepository::replace_sr_konfigurationsprodukte_tx(
                        conn, object_id, tenant, kp,
                    )
                    .await?,
                    "SR",
                )
            {
                out.push(event(false)?);
            }
        }
        // The Änderung der Lokationsbündelstruktur (55173 / 55175) names the
        // bündel by its Marktlokation; the patch places each object in it.
        "LOKATIONSBUENDEL" => {
            let Some(aenderung) = &buendel else {
                return Ok(out);
            };
            if changed(
                PgLokationsbuendelRepository::apply_aenderung_tx(conn, tenant, aenderung).await?,
                "Lokationsbündel",
            ) {
                out.push(event(true)?);
            }
        }
        // MeLo standorteigenschaften deep attributes still travel in
        // characteristic groups whose per-attribute mapping is gated on the
        // §14a UTILMD AHB. Acknowledged without a typed apply.
        other => debug!(
            objekt = other,
            object_id,
            pid,
            "event_ingest: Stammdatenänderung apply for this object is source-gated (§14a AHB) — acknowledged only"
        ),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_supply_withdrawal_requires_the_signed_original_supplier_process() {
        let mut event = serde_json::from_value(serde_json::json!({
            "id": "delivery", "source": "/makod", "specversion": "1.0",
            "type": mako_events::mako::PROCESS_COMPLETED, "time": "2026-03-31T22:30:00Z",
            "subject": uuid::Uuid::new_v4(), "makoworkflow":"geli-gas-lf-anmeldung", "makopid":44023,
            "data":{"pid":44023,"accepted":true,"outcome":"cancelled","antwortcode":"E15","codeliste":"G_0004"}
        })).unwrap();
        assert!(super::withdrawal_identity(&event).is_ok());
        event.extensions.makoworkflow = Some("geli-gas-stornierung".into());
        assert!(super::withdrawal_identity(&event).is_err());
        event.extensions.makoworkflow = Some("geli-gas-supplier-change".into());
        assert!(super::withdrawal_identity(&event).is_ok());
        event.data["antwortcode"] = "ZE1".into();
        assert!(super::withdrawal_identity(&event).is_err());
        event.data["antwortcode"] = "E15".into();
        // The Strom twin: 55023 from `S_0086`, on the Lieferant's Anfrage.
        event.extensions.makopid = Some(55_023);
        assert!(super::withdrawal_identity(&event).is_err());
        event.data["pid"] = 55_023.into();
        event.data["codeliste"] = "S_0086".into();
        assert!(super::withdrawal_identity(&event).is_err());
        event.extensions.makoworkflow = Some("gpke-lf-anmeldung".into());
        assert!(super::withdrawal_identity(&event).is_ok());
        event.data["codeliste"] = "G_0004".into();
        assert!(super::withdrawal_identity(&event).is_err());
        event.data["codeliste"] = "S_0086".into();
        assert!(super::withdrawal_identity(&event).is_ok());
        assert!(super::cancelled_registration(
            55_023,
            &serde_json::json!({"outcome":"cancelled","new_supplier":"9900555000003"})
        ));
        event.subject = None;
        assert!(super::withdrawal_identity(&event).is_err());
    }

    #[test]
    fn reqote_forwarding_binds_the_original_tenant_and_request_workflow() {
        use super::{InboundMakoEvent, verify_request_receipt};
        let tenant = "stadtwerke-musterstadt";
        let document = serde_json::json!({
            "specversion":"1.0", "id":"req-1", "subject":uuid::Uuid::new_v4(),
            "type":mako_events::mako::PROCESS_INITIATED, "time":"2026-10-12T08:00:00Z",
            "source":mako_service::source("makod", &mako_engine::ids::TenantId::from_tenant(tenant).to_string()),
            "makopid":35002, "makoworkflow":mako_wim::PREISANFRAGE_WORKFLOW_NAME, "data":{"pid":35002}
        });
        let receipt = |v| serde_json::from_value::<InboundMakoEvent>(v).unwrap();
        let event = receipt(document.clone());
        assert!(verify_request_receipt(&event, tenant).is_ok());
        assert!(verify_request_receipt(&event, "another-operator").is_err());
        for (field, value) in [
            ("makopid", serde_json::json!(35003)),
            ("makoworkflow", "gpke-supplier-change".into()),
        ] {
            let mut changed = document.clone();
            changed[field] = value;
            assert!(verify_request_receipt(&receipt(changed), tenant).is_err());
        }
    }

    #[test]
    fn invoice_fanout_requires_verified_upstream_identity() {
        let mut event: super::InboundMakoEvent = serde_json::from_value(serde_json::json!({
            "id": "delivery", "source": "/makod", "specversion": "1.0",
            "type": mako_events::mako::PROCESS_INITIATED, "time": "2026-03-31T22:30:00Z",
            "subject": uuid::Uuid::new_v4(), "data": {"pid": 31002}
        }))
        .unwrap();
        assert!(super::invoice_identity(&event).is_ok());
        event.extensions.makopid = Some(31003);
        assert!(super::invoice_identity(&event).is_err());
        event.extensions.makopid = Some(31002);
        event.subject = None;
        assert!(super::invoice_identity(&event).is_err());
        event.extensions.makopid = None;
        event.data = serde_json::json!({"pid": 29001});
        assert!(super::invoice_identity(&event).is_err());
        event.data = serde_json::json!({"pid": 55001});
        assert!(super::invoice_identity(&event).is_ok());
    }
}
