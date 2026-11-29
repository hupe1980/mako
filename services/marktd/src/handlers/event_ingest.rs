//! Inbound makod CloudEvents handler.
//!
//! Route: `POST /api/v1/mako/events`
//!
//! Receives CloudEvents 1.0 payloads from `makod`'s outbound webhook channel,
//! verifies the Standard Webhooks signature and timestamp, deduplicates via the
//! `processed_events` table, and emits the event onto the internal MPSC channel
//! for the fan-out worker.
//!
//! # Architecture
//!
//! `marktd` is a **pure data hub** — it does not make Anmeldung decisions.
//! Automated STP decisions (NB role) are handled by `processd` via the fan-out
//! subscription.  `marktd` simply:
//!
//! 1. Verifies the HMAC signature
//! 2. Deduplicates via `processed_events`
//! 3. Enriches the event with `marktrole` and emits to all subscribers
//! 4. Derives `VersorgungsStatus` for the Anmeldung PIDs 55001/55077/44001
//!    (announce), their confirmations 55002/55078/44002, their rejections
//!    55003/55080/44003 (clear the announcement), 55005/44005 and the NB's
//!    Lieferende 55008 / 55007 ohne Antwort (end + gap detection) and
//!    55013/44013 (begin Ersatz-/Grundversorgung)
//!
//! Idempotency: duplicate event IDs return `202 Accepted` without re-processing.

use crate::state::AppState;
use rust_decimal::Decimal;
use std::sync::Arc;

use crate::pg::{PgNeLoRepository, PgTechnischeRessourceRepository, PgTrancheRepository};
use axum::{
    Extension,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use mako_markt::cloudevents::{EventExtensions, InboundMakoEvent, MarktEvent};
use mako_service::ApiError;
use sqlx::PgPool;
use tracing::{debug, warn};

/// Newtype wrapper for the inbound webhook secret so it can be used as an axum
/// Extension.  `None` means signature verification is disabled.
#[derive(Clone, Debug)]
pub struct InboundWebhookSecret(pub Option<String>);

/// A signed fan-out must preserve the identity and provenance of its upstream invoice.
fn invoice_identity(event: &InboundMakoEvent, signature_verified: bool) -> Result<(), ApiError> {
    let pid = event.data["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok());
    let actionable = |p| mako_markt::cloudevents::invoice_receipt_pid(p) || p == 29_001;
    if event.ce_type != mako_events::mako::PROCESS_INITIATED
        || !pid.is_some_and(actionable) && !event.makopid.is_some_and(actionable)
    {
        return Ok(());
    }
    if !signature_verified {
        return Err(ApiError::unauthorized(
            "invoice events require an authenticated makod delivery",
        )
        .with_code("invoice_receipt_unverified"));
    }
    if event.process_id().is_none() || event.makopid.is_some() && event.makopid != pid {
        return Err(ApiError::unprocessable(
            "invoice event requires its process UUID and matching PID",
        )
        .with_code("invoice_identity_invalid"));
    }
    Ok(())
}

/// `POST /api/v1/mako/events`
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
    // 1. Verify the inbound signature through the shared verifier, which also
    //    refuses a stale `webhook-timestamp` — this is the ingest every other
    //    service's events arrive on, so a replay here re-enters the fan-out.
    if let Err(err) =
        mako_service::webhook::verify_configured_request(secret.0.as_deref(), &headers, &body)
    {
        warn!(%err, "event_ingest: refused");
        return StatusCode::from(err).into_response();
    }
    if secret.0.is_none() {
        warn!("event_ingest: no inbound secret configured — accepting unverified (dev mode)");
    }

    // 2. Deserialize.
    let event: InboundMakoEvent = match serde_json::from_slice(&body) {
        Ok(e) => e,
        Err(err) => {
            warn!(%err, "event_ingest: failed to deserialize CloudEvent");
            return ApiError::bad_request(format!("body is not a CloudEvents 1.0 event: {err}"))
                .into_response();
        }
    };

    if let Err(error) = invoice_identity(&event, secret.0.is_some()) {
        return error.into_response();
    }
    let process_id_for_vs = event.process_id();
    let assignment_event = event
        .makopid
        .is_some_and(|pid| match event.ce_type.as_str() {
            mako_events::mako::PROCESS_INITIATED => ANMELDUNG_PIDS.contains(&pid),
            mako_events::mako::PROCESS_COMPLETED => {
                ANMELDUNG_BESTAETIGT_PIDS.contains(&pid) || ANMELDUNG_ABGELEHNT_PIDS.contains(&pid)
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

    match sqlx::query("INSERT INTO processed_events (event_id) VALUES ($1)")
        .bind(&event.id)
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {}
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            debug!(event_id = %event.id, "event_ingest: duplicate, skipping");
            return StatusCode::ACCEPTED.into_response();
        }
        Err(e) => {
            return ApiError::internal(anyhow::Error::from(e).context(format!(
                "event_ingest: idempotency insert for event {}",
                event.id
            )))
            .into_response();
        }
    }

    // 4. Re-emit as MarktEvent enriched with the deployment tenant in the source.
    //
    // Phase 1 — capture values needed for VersorgungsStatus derivation before
    // event fields are moved into MarktEvent.
    let ce_type_for_vs = event.ce_type.clone();
    let event_id_for_vs = event.id.clone();
    let pid_for_vs = event.makopid;
    let data_for_vs = event.data.clone();
    // The makod process UUID is the CloudEvent *subject*, not its `id`: the id
    // names a delivery envelope, `last_process_id` names the market process.

    let markt_event = event.into_markt_event(&state.tenant);

    // The deduplication marker, projections and fan-out commit together so makod can retry a failed apply.
    if let Err(e) = derive_msb_zuordnung(
        &mut tx,
        &state.tenant,
        &ce_type_for_vs,
        pid_for_vs,
        &data_for_vs,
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
        &ce_type_for_vs,
        pid_for_vs,
        &data_for_vs,
    )
    .await
    {
        return ApiError::internal(anyhow::Error::from(e).context(format!(
            "event_ingest: Zuordnungsermächtigung for event {event_id_for_vs} failed — rolling back"
        )))
        .into_response();
    }

    let derived = match derive_supply_state(
        &mut tx,
        &state.tenant,
        &ce_type_for_vs,
        pid_for_vs,
        &data_for_vs,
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

    // GPKE Teil 4 / GeLi Gas Stammdatenänderung apply — object-generic, on the
    // same transaction. The workflow tags the ProcessCompleted with the
    // `objekt` marker; it is routed to the matching typed-column patch.
    // Non-MaLo object IDs (MeLo DE+31, NeLo EIC, Tranche) are not valid
    // MaLo-IDs, so this runs off the raw `malo_id` string. A failed apply rolls
    // the marker back: committed alone, it would answer makod's redelivery as a
    // duplicate and the change would never be applied.
    let mut stammdaten_events = Vec::new();
    if ce_type_for_vs == mako_events::mako::PROCESS_COMPLETED
        && let Some(pid) = pid_for_vs
        && let Some(object_id) = data_for_vs.get("malo_id").and_then(|v| v.as_str())
        && let Some(patch_val) = data_for_vs.get("stammdaten_patch")
    {
        let objekt = data_for_vs
            .get("objekt")
            .and_then(|v| v.as_str())
            .unwrap_or("MARKTLOKATION");
        let aenderungsdatum = data_for_vs.get("aenderungsdatum").and_then(|v| v.as_str());
        match apply_object_stammdaten(
            &mut tx,
            &state.tenant,
            objekt,
            object_id,
            pid,
            aenderungsdatum,
            patch_val,
        )
        .await
        {
            Ok(evts) => stammdaten_events = evts,
            Err(e) => {
                return ApiError::internal(anyhow::Error::from(e).context(format!(
                    "event_ingest: Stammdatenänderung apply for event {event_id_for_vs} failed — rolling back"
                )))
                .into_response();
            }
        }
    }

    // 6. Durable, persist-before-fan-out: the relayed event and every derived
    //    event are enqueued on the same transaction as the idempotency marker,
    //    so a crash can never leave the marker committed without the events.
    for evt in std::iter::once(&markt_event)
        .chain(derived.iter())
        .chain(stammdaten_events.iter())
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
        crate::pg::MsbDetails::default(),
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
    MarktEvent::new(
        tenant,
        mako_events::markt::VERSORGUNG_GAP_DETECTED,
        malo_str.to_owned(),
        serde_json::json!({
            "malo_id":   malo_str,
            "nb_mp_id":  nb_mp_id,
            "pid":       pid,
            "sparte":    sparte,
            "gap_from":  gap_from.to_string(),
            "gap_until": gap_until.map(|d| d.to_string()),
        }),
    )
    .with_extensions(EventExtensions {
        marktmaloid: Some(malo_str.to_owned()),
        makopid: Some(pid),
        marktsparte: Some(sparte.to_owned()),
        ..Default::default()
    })
}

/// Whether a completion with `pid` ends a Lieferant's Zuordnung.
///
/// 55005 / 44005 confirm the Lieferant's own Abmeldung. The NB ends one of its
/// own accord with a 55007 (GPKE Teil 2 Kap. 2.5.2.2, S. 60–62): „Im Fall der
/// Zustimmung des LF beendet der NB die Zuordnung … zum Zuordnungsende" — the
/// 55008 — and „Antwortet der LF in Prozessschritt 2 nicht fristgerecht, beendet
/// der NB die Zuordnung" — the 55007 the NB sends `ohne_antwort`. A 55009 leaves
/// the LF zugeordnet, and a completion whose verdict is a refusal ends nothing.
fn ends_supply(pid: u32, data: &serde_json::Value) -> bool {
    if data.get("accepted").and_then(serde_json::Value::as_bool) == Some(false) {
        return false;
    }
    match pid {
        55005 | 44005 | 55008 => true,
        55007 => {
            data.get("ohne_antwort")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        }
        _ => false,
    }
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
    // Non-MaLo objects (MeLo, NeLo, Tranche) carry no supply state.
    let Ok(malo_id) = malo_str.parse::<mako_markt::domain::MaloId>() else {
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
            warn!(pid, ?process_id, malo_id = %malo_str, "Anmeldung has no resolved percentage for supply projection");
        }
        if let (Some(lf_mp_id_next), Some(nb_mp_id), Some(prozent)) =
            (lf_mp_id_next, nb_mp_id.as_deref(), share)
        {
            let lf_next_lieferbeginn = data
                .get("process_date")
                .and_then(|v| v.as_str())
                .and_then(parse_civil_date);
            let tranche_id = data.get("tranche_id").and_then(|v| v.as_str());
            transitioned = Vs::announce_lf_next_tx(
                conn,
                &malo_id,
                tenant,
                lf_mp_id_next,
                lf_next_lieferbeginn,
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
        let fall_b = data
            .get("lfa_lieferende")
            .and_then(|v| v.as_str())
            .and_then(parse_civil_date);
        transitioned =
            Vs::confirm_supply_tx(conn, &malo_id, tenant, confirmed, process_id, fall_b).await?;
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
    } else if is_completed && ends_supply(pid, data) {
        // Bestätigung Lieferende — active LF removed; the pending transition is
        // preserved. The Lieferende is the *contractual* end date carried by the
        // process, not the day the confirmation happened to be ingested; billing
        // period boundaries and the EoG Zuordnungsbeginn are both derived from it.
        let lieferende = data
            .get("process_date")
            .and_then(|v| v.as_str())
            .and_then(parse_civil_date);
        // `old_supplier` names which assignment ends; absent, every running one
        // does, which is what an untranchierte Marktlokation's Lieferende means.
        let old_supplier = data.get("old_supplier").and_then(|v| v.as_str());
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
            process_id,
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
        events.push(
            MarktEvent::new(
                tenant,
                mako_events::markt::VERSORGUNG_EOG_BEGONNEN,
                malo_str.to_owned(),
                serde_json::json!({
                    "malo_id":     malo_str,
                    "gv_mp_id":    gv,
                    "nb_mp_id":    nb_mp_id,
                    // processd keys its EoG case log on this.
                    "sparte":      sparte,
                    "eog_art":     status.to_string(),
                    "eog_seit":    eog_seit.map(|d| d.to_string()),
                    "bilanzkreis": bilanzkreis,
                    "haushaltskunde": data.get("haushaltskunde").cloned(),
                }),
            )
            .with_extensions(EventExtensions {
                marktmaloid: Some(malo_str.to_owned()),
                makopid: Some(pid),
                marktsparte: Some(sparte.to_owned()),
                ..Default::default()
            }),
        );
    } else if is_completed && ANMELDUNG_ABGELEHNT_PIDS.contains(&pid) {
        let refused = data.get("new_supplier").and_then(|v| v.as_str());
        transitioned = Vs::clear_lf_next_tx(conn, &malo_id, tenant, refused, process_id).await?;
    }

    if transitioned {
        events.push(versorgung_changed(conn, tenant, &malo_id, malo_str, sparte, pid).await?);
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
    #[expect(
        clippy::type_complexity,
        reason = "the type is spelled once, where it is used"
    )]
    let row: Option<(
        String,
        serde_json::Value,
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

    let data = row.map_or_else(
        || serde_json::json!({ "malo_id": malo_str, "sparte": sparte, "pid": pid }),
        |(lieferstatus, zuordnungen, lieferende, eog_seit, version)| {
            // The one-supplier shorthand, for subscribers that only ever see
            // untranchierte Marktlokationen. `null` when several hold it —
            // there is no single supplier, and naming one arbitrarily would be
            // worse than naming none.
            let only = |status: &str| {
                let mut it = zuordnungen
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|z| z.get("status").and_then(|s| s.as_str()) == Some(status));
                let first = it.next()?;
                it.next().is_none().then_some(first)
            };
            let aktiv = only("Aktiv");
            let angekuendigt = only("Angekuendigt");
            let field = |z: Option<&serde_json::Value>, k: &str| {
                z.and_then(|z| z.get(k))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null)
            };
            serde_json::json!({
                "malo_id":              malo_str,
                "sparte":               sparte,
                "pid":                  pid,
                "lieferstatus":         lieferstatus,
                "lf_mp_id":             field(aktiv, "lf_mp_id"),
                "lf_mp_id_next":        field(angekuendigt, "lf_mp_id"),
                "lf_next_lieferbeginn": field(angekuendigt, "zuordnungsbeginn"),
                "lieferbeginn":         field(aktiv, "zuordnungsbeginn"),
                "zuordnungen":          zuordnungen,
                "lieferende":           lieferende.map(|d| d.to_string()),
                "eog_seit":             eog_seit.map(|d| d.to_string()),
                "version":              version,
            })
        },
    );

    Ok(MarktEvent::new(
        tenant,
        mako_events::markt::VERSORGUNG_CHANGED,
        malo_str.to_owned(),
        data,
    )
    .with_extensions(EventExtensions {
        marktmaloid: Some(malo_str.to_owned()),
        makopid: Some(pid),
        marktsparte: Some(sparte.to_owned()),
        ..Default::default()
    }))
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
/// `ProcessCompleted` with `objekt` (`MARKTLOKATION` / `MESSLOKATION` /
/// `NETZLOKATION` / `TRANCHE`) and the object's own location id, and we route to
/// the matching `patch_stammdaten`. §14a SR/TR objects carry no grounded generic
/// attributes (source-gated) and fall through to an acknowledged-only log.
///
/// An unknown object, an invalid id or an empty patch is a no-op; a database
/// failure is returned, so the caller rolls the idempotency marker back and
/// makod redelivers.
async fn apply_object_stammdaten(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    objekt: &str,
    object_id: &str,
    pid: u32,
    aenderungsdatum: Option<&str>,
    patch_val: &serde_json::Value,
) -> Result<Vec<MarktEvent>, mako_markt::error::MdmError> {
    use crate::pg::{
        MsbDetails, PgMaloRepository, PgMeloMsbRepository, PgMeloRepository,
        PgSteuerbareRessourceRepository,
    };
    use mako_markt::repository::{
        MaloStammdatenPatch, MeloStammdatenPatch, NeloStammdatenPatch,
        SteuerbareRessourceStammdatenPatch, TechnischeRessourceStammdatenPatch,
        TrancheStammdatenPatch,
    };

    let event = |ce_type: &'static str, is_malo: bool| {
        MarktEvent::new(
            tenant,
            ce_type,
            object_id.to_owned(),
            serde_json::json!({
                "object_id": object_id,
                "objekt":    objekt,
                "pid":       pid,
                "patch":     patch_val,
            }),
        )
        .with_extensions(EventExtensions {
            marktmaloid: is_malo.then(|| object_id.to_owned()),
            makopid: Some(pid),
            ..Default::default()
        })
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

    match objekt {
        // The Paket-ID change is carried on the MaLo (LOC+Z16).
        "MARKTLOKATION" | "PAKET_ID" => {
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
                out.push(event(mako_events::markt::MALO_STAMMDATEN_GEAENDERT, true));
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
                    MsbDetails::default(),
                )
                .await?;
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
                out.push(event(mako_events::markt::STAMMDATEN_GEAENDERT, false));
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
    fn invoice_fanout_requires_verified_upstream_identity() {
        let mut event: super::InboundMakoEvent = serde_json::from_value(serde_json::json!({
            "id": "delivery", "source": "/makod", "specversion": "1.0",
            "type": mako_events::mako::PROCESS_INITIATED, "time": "2026-03-31T22:30:00Z",
            "subject": uuid::Uuid::new_v4(), "data": {"pid": 31002}
        }))
        .unwrap();
        assert!(super::invoice_identity(&event, false).is_err());
        assert!(super::invoice_identity(&event, true).is_ok());
        event.makopid = Some(31003);
        assert!(super::invoice_identity(&event, true).is_err());
        event.makopid = Some(31002);
        event.subject = None;
        assert!(super::invoice_identity(&event, true).is_err());
        event.makopid = None;
        event.data = serde_json::json!({"pid": 29001});
        assert!(super::invoice_identity(&event, false).is_err());
        event.data = serde_json::json!({"pid": 55001});
        assert!(super::invoice_identity(&event, false).is_ok());
    }
}
