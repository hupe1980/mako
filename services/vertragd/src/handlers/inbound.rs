//! Signed inbound webhooks: MaKo process outcomes and accepted CPQ quotations.
//!
//! Each route verifies the signed delivery and its tenant-specific publisher
//! before claiming a receipt or changing supply.

use std::sync::Arc;

use axum::{Extension, body::Bytes, http::HeaderMap, http::StatusCode};
use mako_service::{ApiError, ApiResult, Json};
use time::Date;
use uuid::Uuid;

use super::Ctx;
use crate::{
    angebot_bo4e,
    domain::{self, Vertragsart},
    events::{self, parse_mako_outcome},
    outbound, pg,
};

/// Reject a body whose signature does not match before it can mutate anything.
fn verify_signature(
    secret: Option<&str>,
    headers: &HeaderMap,
    body: &Bytes,
) -> ApiResult<mako_service::webhook::WebhookId> {
    mako_service::webhook::verify_configured_request(secret, headers, body).map_err(|err| {
        tracing::warn!(%err, "vertragd: inbound webhook refused");
        ApiError::from(err)
    })
}

// ── MaKo process outcomes ─────────────────────────────────────────────────────

/// `POST /api/v1/events` — inbound CloudEvents forwarded by `marktd`.
///
/// A confirmation moves the component into supply and, in the same
/// transaction, enqueues everything that follows from it: the GPKE
/// Beginnablesung, the tariff assignment `billingd` prices from, the billing
/// account, and — once every commodity is in supply — `de.mako.vertrag.aktiv`. None
/// of that is a detached task any more, so a restart mid-confirmation costs a
/// retry rather than a lost obligation.
#[utoipa::path(
    post,
    path = "/api/v1/events",
    tag = "inbound",
    request_body(content = serde_json::Value, description = "A CloudEvent, signed with the `inbound_secret` (Standard Webhooks)"),
    responses(
        (status = 200, description = "Done"),
        (status = 400, description = "Not a CloudEvent", body = ApiError),
        (status = 401, description = "The signature does not verify", body = ApiError),
    )
)]
pub async fn cloud_event(
    Extension(ctx): Extension<Arc<Ctx>>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let signed_id = verify_signature(ctx.cfg.inbound_secret.as_deref(), &headers, &body)?;
    let ce = mako_service::webhook::decode_event(ctx.tenant(), &body)?;

    let (source, ce_id) = event_identity(&ce, &signed_id)?;
    let ce_type = ce["type"]
        .as_str()
        .filter(|kind| !kind.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("CloudEvent type is required").with_code("missing_event_type")
        })?;
    if ce_type == mako_events::tarif::ANGEBOT_ANGENOMMEN {
        return Err(
            ApiError::bad_request("Send accepted quotations to /api/v1/webhooks/angebot")
                .with_code("wrong_event_endpoint"),
        );
    }

    mako_service::webhook::require_event_source(
        &ce,
        &mako_service::source("marktd", ctx.tenant()),
    )?;
    mako_service::webhook::event_pid(&ce)?;

    // The marker commits with the work it marks: committed alone, a failure
    // after it turns makod's redelivery into a deduplicated 200 and the
    // Vertragskomponente never reaches `BESTAETIGT`.
    let mut tx = ctx
        .pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    if !pg::idempotent_event(&mut tx, ctx.tenant(), source, ce_id, &body).await? {
        return Ok(StatusCode::OK);
    }

    if matches!(
        ce_type,
        mako_events::mako::PROCESS_COMPLETED
            | mako_events::mako::APERAK_REJECTED
            | mako_events::mako::ANTWORTFRIST_ABGELAUFEN
    ) && (ce.get("subject").is_some() || ce["data"].get("process_id").is_some())
    {
        let process_id = events::process_reference(&ce).ok_or_else(|| {
            ApiError::unprocessable("inconsistent process reference")
                .with_code("event_reference_invalid")
        })?;
        if ce_type != mako_events::mako::ANTWORTFRIST_ABGELAUFEN {
            let component: Option<pg::VertragskomponenteRow> = sqlx::query_as(
                "SELECT k.* FROM vertragskomponenten k
                   JOIN versorgungsvertraege v ON v.id=k.vertrag_id AND v.tenant=k.tenant
                  WHERE k.mako_process_id=$1 AND k.tenant=$2 FOR UPDATE OF v,k",
            )
            .bind(process_id)
            .bind(ctx.tenant())
            .fetch_optional(&mut *tx)
            .await
            .map_err(ApiError::internal)?;
            if let Some(k) = component {
                if k.storno_anmeldung.is_some() {
                    antwort_nach_vertragsstornierung(&ctx, &mut tx, &k, &ce, ce_id).await?;
                } else if ce["data"]["outcome"] == "cancelled" {
                    anmeldung_storniert(&ctx, &mut tx, &k, &ce, ce_id).await?;
                } else {
                    let outcome =
                        checked_answer(&ce, &k.sparte, &k.lf_mp_id, AnswerKind::Anmeldung)?;
                    if matches!(k.status.as_str(), "ANGELEGT" | "ANGEMELDET") {
                        apply_outcome(&ctx, &mut tx, &k, &outcome, Some(ce_id)).await?;
                    }
                }
            }
        }
    }
    super::market::apply(&ctx, &mut tx, ce_type, &ce).await?;
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(StatusCode::OK)
}

/// The receiver confirmed the Stornierung of a component's Anmeldung —
/// UTILMD 55023 (Strom) or 44023 (Gas). No supply begins under the withdrawn
/// Anmeldung, so a component still waiting on it ends `STORNIERT`, as under
/// the contract's own Stornierung, the contract's status follows its
/// components, and the end is announced once ([`storniert_melden`]). A
/// component that already left that wait is left as it is.
async fn anmeldung_storniert(
    ctx: &Ctx,
    tx: &mut sqlx::PgConnection,
    k: &pg::VertragskomponenteRow,
    ce: &serde_json::Value,
    cause: &str,
) -> ApiResult<()> {
    let data = &ce["data"];
    checked_cancellation(k, data)?;
    if !matches!(k.status.as_str(), "ANGELEGT" | "ANGEMELDET") {
        return Ok(());
    }
    if !pg::update_komponente_status(&mut *tx, k.id, "STORNIERT", None, None, None, None)
        .await
        .map_err(ApiError::Internal)?
    {
        return Ok(());
    }
    let alle = pg::list_komponenten(&mut *tx, k.vertrag_id)
        .await
        .map_err(ApiError::Internal)?;
    let vertrag_status = pg::derive_vertrag_status(&alle);
    pg::update_vertrag_status(&mut *tx, k.vertrag_id, ctx.tenant(), vertrag_status)
        .await
        .map_err(ApiError::Internal)?;
    storniert_melden(
        ctx,
        tx,
        k,
        &alle,
        Storniert {
            anlass: events::StornierungsAnlass::Marktantwort,
            antwortcode: data["antwortcode"].as_str().map(str::to_owned),
            codeliste: data["codeliste"].as_str().map(str::to_owned),
            cause: Some(cause),
            vertrag_storniert: vertrag_status == "STORNIERT",
        },
    )
    .await?;
    // The contract may now be STORNIERT, which its own Stornierung refuses:
    // a Kündigung still in force at the old supplier is named here or never.
    let markiert = pg::storno_kuendigung_markieren(&mut *tx, k.id)
        .await
        .map_err(ApiError::Internal)?;
    super::vertraege::marktprozesse_offen_melden(
        tx,
        ctx.tenant(),
        markiert.as_slice(),
        Some(cause),
    )
    .await?;
    Ok(())
}

/// A confirmed Stornierung must name the component's Sparte — 55023 (Strom)
/// or 44023 (Gas) — and, where it names a supplier, this one.
fn checked_cancellation(k: &pg::VertragskomponenteRow, data: &serde_json::Value) -> ApiResult<()> {
    let sparte = match data["pid"].as_u64() {
        Some(55_023) => "STROM",
        Some(44_023) => "GAS",
        _ => return Err(invalid_answer()),
    };
    if sparte != k.sparte
        || data["accepted"] != true
        || data
            .get("new_supplier")
            .is_some_and(|lf| lf.as_str() != Some(k.lf_mp_id.as_str()))
    {
        return Err(invalid_answer());
    }
    Ok(())
}

/// The market answered an Anmeldung whose component the contract had already
/// ended (`storno_anmeldung`). The component stays `STORNIERT` — the
/// contract is over — and the answer is recorded on the mark and announced
/// as `de.mako.vertrag.stornierung.marktprozess`: a confirmation leaves the
/// Marktlokation zugeordnet with no contract, which a person resolves; a
/// refusal or a confirmed Stornierung ends the market process. Answering 200
/// without the record would drop the confirmation where nobody sees it.
///
/// An answer that does not move the mark records nothing, so a redelivery
/// under a new event id announces nothing twice. The mark of the component's
/// Kündigung beim Vorversorger is not touched.
async fn antwort_nach_vertragsstornierung(
    ctx: &Ctx,
    tx: &mut sqlx::PgConnection,
    k: &pg::VertragskomponenteRow,
    ce: &serde_json::Value,
    cause: &str,
) -> ApiResult<()> {
    let data = &ce["data"];
    let (stand, antwortcode, codeliste) = if data["outcome"] == "cancelled" {
        checked_cancellation(k, data)?;
        (
            events::StornoMarktprozess::Beendet,
            data["antwortcode"].as_str().map(str::to_owned),
            data["codeliste"].as_str().map(str::to_owned),
        )
    } else {
        let outcome = checked_answer(ce, &k.sparte, &k.lf_mp_id, AnswerKind::Anmeldung)?;
        let stand = if outcome.confirmed {
            events::StornoMarktprozess::Bestaetigt
        } else {
            events::StornoMarktprozess::Beendet
        };
        (stand, outcome.antwortcode, outcome.antwort_codeliste)
    };
    let vorgang = events::Marktvorgang::Anmeldung;
    if !pg::storno_marke_fortschreiben(&mut *tx, k.id, vorgang, stand)
        .await
        .map_err(ApiError::Internal)?
    {
        return Ok(());
    }
    events::storno_marktprozess_melden(
        tx,
        ctx.tenant(),
        k,
        events::Marktprozessstand {
            vorgang,
            stand,
            antwortcode,
            codeliste,
            cause: Some(cause),
        },
    )
    .await
    .map_err(ApiError::Internal)
}

/// What one ended component's announcement carries beside the component.
pub(super) struct Storniert<'a> {
    pub anlass: events::StornierungsAnlass,
    pub antwortcode: Option<String>,
    pub codeliste: Option<String>,
    /// The inbound event that caused the end, where one did.
    pub cause: Option<&'a str>,
    /// This component's end leaves the whole contract `STORNIERT`.
    pub vertrag_storniert: bool,
}

/// Announce, in the caller's transaction, that component `k` ended
/// `STORNIERT` before supply began: `de.mako.vertrag.lieferbeginn.storniert`
/// as the order item's state for an ordered component and as the native
/// payload otherwise. Where it leaves the whole contract `STORNIERT`
/// (`vertrag_storniert`), the product's `cancelled` transition follows, on
/// either route. A contract that ends `ABGELEHNT` — a component the market
/// refused beside the ones ended here — announces no product transition:
/// `product-lifecycle@1` as this service emits it has no state for a refused
/// product, and its order reports the refusal.
///
/// `alle` is the contract's components as the update left them.
pub(super) async fn storniert_melden(
    ctx: &Ctx,
    tx: &mut sqlx::PgConnection,
    k: &pg::VertragskomponenteRow,
    alle: &[pg::VertragskomponenteRow],
    s: Storniert<'_>,
) -> ApiResult<()> {
    let fact = events::LieferbeginnStorniert {
        vertrag: pg::vertraege::vertragsbezug(tx, k.vertrag_id, ctx.tenant())
            .await
            .map_err(ApiError::Internal)?,
        komponente: events::Komponentenbezug {
            komp_id: k.id,
            sparte: k.sparte.clone(),
            malo_id: k.malo_id.clone(),
            lieferbeginn: k.lieferbeginn.to_string(),
        },
        anlass: s.anlass,
        antwortcode: s.antwortcode,
        codeliste: s.codeliste,
    };
    let order = if k.order_item_id.is_some() {
        Some(
            pg::bestellungen::fetch_bestellung_by_vertrag(&mut *tx, ctx.tenant(), k.vertrag_id)
                .await
                .map_err(ApiError::Internal)?
                .ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!("ordered component has no order"))
                })?,
        )
    } else {
        None
    };
    let mut envelopes = Vec::with_capacity(2);
    envelopes.push(match &order {
        Some(order) => events::market_order_event(
            ctx.tenant(),
            order,
            alle,
            k.malo_id.as_deref(),
            s.cause,
            fact.clone(),
        )
        .map_err(ApiError::Internal)?,
        None => {
            let event = events::typed_event(
                k.vertrag_id,
                ctx.tenant(),
                &events::MarketWithdrawal::Native(fact.clone()),
            )
            .map_err(ApiError::internal)?;
            match s.cause {
                Some(cause) => event.extension("causationid", cause),
                None => event,
            }
        }
    });
    if s.vertrag_storniert {
        // `created` is the only state a contract can end `STORNIERT` from: a
        // confirmed component makes it AKTIV or TEILERFUELLUNG, and neither
        // the Stornierung nor the derived status leaves those for STORNIERT.
        let product = events::product_transition(
            tx,
            ctx.tenant(),
            k.vertrag_id,
            mako_fristen::heute(),
            events::PreviousState::Created,
            fact,
        )
        .await
        .map_err(ApiError::Internal)?;
        let mut event = events::typed_event(
            k.vertrag_id,
            ctx.tenant(),
            &events::MarketWithdrawal::Product(product),
        )
        .map_err(ApiError::internal)?
        .with_dataschema("urn:open-utility-stack:product-lifecycle:1")
        .with_partition_key(k.vertrag_id.to_string());
        if let Some(cause) = s.cause {
            event = event.extension("causationid", cause);
        }
        if let Some(order) = &order {
            event = event.extension("correlationid", order.id.to_string());
        }
        envelopes.push(event);
    }
    for event in &envelopes {
        mako_service::outbox::enqueue(&mut *tx, event)
            .await
            .map_err(ApiError::internal)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnswerKind {
    Anmeldung,
    Kuendigung,
}

#[must_use = "only matching answers settle a component"]
pub(super) fn checked_answer(
    ce: &serde_json::Value,
    sector: &str,
    supplier: &str,
    kind: AnswerKind,
) -> ApiResult<events::MakoOutcome> {
    let outcome = parse_mako_outcome(ce).ok_or_else(invalid_answer)?;
    let data = &ce["data"];
    if ce["type"] == mako_events::mako::PROCESS_COMPLETED
        && let Some(pid) = data.get("pid").or_else(|| ce.get("makopid"))
    {
        let expected = match pid.as_u64() {
            Some(55002 | 55078) => (AnswerKind::Anmeldung, "STROM", true),
            Some(55003 | 55080) => (AnswerKind::Anmeldung, "STROM", false),
            Some(44002) => (AnswerKind::Anmeldung, "GAS", true),
            Some(44003) => (AnswerKind::Anmeldung, "GAS", false),
            Some(55017) => (AnswerKind::Kuendigung, "STROM", true),
            Some(55018) => (AnswerKind::Kuendigung, "STROM", false),
            Some(44017) => (AnswerKind::Kuendigung, "GAS", true),
            Some(44018) => (AnswerKind::Kuendigung, "GAS", false),
            _ => return Err(invalid_answer()),
        };
        if expected != (kind, sector, outcome.confirmed) {
            return Err(invalid_answer());
        }
    }
    if data
        .get("new_supplier")
        .is_some_and(|lf| lf.as_str() != Some(supplier))
        || data.get("malo_id").is_some_and(|id| {
            id.as_str()
                .is_none_or(|s| s.parse::<rubo4e::identifiers::MaloId>().is_err())
        })
    {
        return Err(invalid_answer());
    }
    Ok(outcome)
}

pub(super) fn invalid_answer() -> ApiError {
    ApiError::unprocessable("the market answer must agree with the addressed process")
        .with_code("market_answer_invalid")
}

fn event_identity<'a>(
    ce: &'a serde_json::Value,
    signed_id: &mako_service::webhook::WebhookId,
) -> ApiResult<(&'a str, &'a str)> {
    if ce["specversion"] != "1.0" {
        return Err(
            ApiError::bad_request("expected CloudEvents 1.0").with_code("invalid_event_version")
        );
    }
    let id = ce["id"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.chars().count() <= 256)
        .ok_or_else(|| {
            ApiError::bad_request("CloudEvent id must contain 1 to 256 characters")
                .with_code("invalid_event_id")
        })?;
    mako_service::webhook::require_event_id(signed_id, id)?;
    let source = ce["source"]
        .as_str()
        .filter(|source| !source.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("CloudEvent source is required").with_code("missing_event_source")
        })?;
    if !mako_service::cloudevent::accepts_handling(ce) {
        return Err(ApiError::unprocessable("invalid event handling metadata")
            .with_code("event_handling_invalid"));
    }
    Ok((source, id))
}

/// Apply one process outcome to one component and everything downstream of it,
/// on the inbound event's transaction.
pub(super) async fn apply_outcome(
    ctx: &Ctx,
    tx: &mut sqlx::PgConnection,
    k: &pg::VertragskomponenteRow,
    outcome: &crate::events::MakoOutcome,
    registration_cause: Option<&str>,
) -> ApiResult<()> {
    let new_status = if outcome.confirmed {
        "BESTAETIGT"
    } else {
        "ABGELEHNT"
    };
    let applied = pg::update_komponente_status(
        &mut *tx,
        k.id,
        new_status,
        None,
        outcome.malo_id.as_deref(),
        outcome.erc_code.as_deref(),
        outcome.reason.as_deref(),
    )
    .await
    .map_err(ApiError::Internal)?;
    if !applied {
        return Ok(());
    }

    if outcome.confirmed {
        // The MaLo the NB confirmed wins over the one requested — a
        // Lieferbeginn may be answered with a corrected identifier.
        let malo_id = outcome.malo_id.clone().or_else(|| k.malo_id.clone());
        if let Some(malo_id) = malo_id.as_deref() {
            // The Beginnablesung is date-keyed, so a confirmation that moves the
            // Lieferbeginn (an `A51`/`Z01` Bestätigung mit Terminänderung
            // re-delivered against the same component) replaces the order it
            // already scheduled instead of being dropped as a duplicate.
            outbound::enqueue_superseding(
                &mut *tx,
                ctx.tenant(),
                &outbound::ablesung(k.id, malo_id, &k.sparte, false, k.lieferbeginn),
            )
            .await
            .map_err(ApiError::Internal)?;
            // The § 13 BGB status is the contract's; accountingd reads its
            // § 288 BGB rate and Pauschale from what this command carries.
            let verbraucher: Option<bool> = sqlx::query_scalar(
                "SELECT verbraucher FROM versorgungsvertraege WHERE id = $1 AND tenant = $2",
            )
            .bind(k.vertrag_id)
            .bind(ctx.tenant())
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
            outbound::enqueue(
                &mut *tx,
                ctx.tenant(),
                &outbound::abrechnungskonto(k.id, malo_id, &ctx.cfg.lf_mp_id),
            )
            .await
            .map_err(ApiError::Internal)?;
            outbound::enqueue(
                &mut *tx,
                ctx.tenant(),
                &outbound::verbraucher(k.id, malo_id, &ctx.cfg.lf_mp_id, verbraucher),
            )
            .await
            .map_err(ApiError::Internal)?;
        }
    }

    let alle = pg::list_komponenten(&mut *tx, k.vertrag_id)
        .await
        .map_err(ApiError::Internal)?;
    let order = if registration_cause.is_some() && k.order_item_id.is_some() {
        Some(
            pg::bestellungen::fetch_bestellung_by_vertrag(&mut *tx, ctx.tenant(), k.vertrag_id)
                .await
                .map_err(ApiError::Internal)?
                .ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!("ordered component has no order"))
                })?,
        )
    } else {
        None
    };
    if let Some(cause) = registration_cause.filter(|_| k.status != new_status) {
        let vertrag = pg::vertraege::vertragsbezug(tx, k.vertrag_id, ctx.tenant())
            .await
            .map_err(ApiError::Internal)?;
        let location = outcome.malo_id.as_deref().or(k.malo_id.as_deref());
        let komponente = events::Komponentenbezug {
            komp_id: k.id,
            sparte: k.sparte.clone(),
            malo_id: location.map(str::to_owned),
            lieferbeginn: k.lieferbeginn.to_string(),
        };
        let mut envelopes = Vec::new();
        if outcome.confirmed {
            let fact = events::LieferbeginnBestaetigt {
                vertrag,
                komponente,
            };
            let prior = if alle.iter().any(|c| {
                c.id != k.id && matches!(c.status.as_str(), "BESTAETIGT" | "AKTIV" | "BEENDET")
            }) {
                events::PreviousState::PendingActive
            } else {
                events::PreviousState::Created
            };
            let product = events::product_transition(
                tx,
                ctx.tenant(),
                k.vertrag_id,
                k.lieferbeginn,
                prior,
                fact.clone(),
            )
            .await
            .map_err(ApiError::Internal)?
            .for_location(location);
            let mut event = events::typed_event(
                k.vertrag_id,
                ctx.tenant(),
                &events::MarketConfirmation::Product(product),
            )
            .map_err(ApiError::internal)?
            .with_dataschema("urn:open-utility-stack:product-lifecycle:1")
            .with_partition_key(k.vertrag_id.to_string())
            .extension("causationid", cause);
            if let Some(order) = &order {
                event = event.extension("correlationid", order.id.to_string());
                envelopes.push(
                    events::market_order_event(
                        ctx.tenant(),
                        order,
                        &alle,
                        location,
                        Some(cause),
                        fact,
                    )
                    .map_err(ApiError::Internal)?,
                );
            }
            envelopes.push(event);
        } else {
            let fact = events::LieferbeginnAbgelehnt {
                vertrag,
                komponente,
                antwortcode: outcome.erc_code.clone(),
                codeliste: outcome.codeliste.clone(),
                reason: outcome.reason.clone(),
            };
            envelopes.push(match &order {
                Some(order) => events::market_order_event(
                    ctx.tenant(),
                    order,
                    &alle,
                    location,
                    Some(cause),
                    fact,
                )
                .map_err(ApiError::Internal)?,
                None => events::typed_event(
                    k.vertrag_id,
                    ctx.tenant(),
                    &events::MarketRefusal::Native(fact),
                )
                .map_err(ApiError::internal)?
                .extension("causationid", cause),
            });
        }
        for ce in envelopes {
            mako_service::outbox::enqueue(&mut *tx, &ce)
                .await
                .map_err(ApiError::internal)?;
        }
    }

    let status = pg::derive_vertrag_status(&alle);
    let changed = pg::update_vertrag_status(&mut *tx, k.vertrag_id, ctx.tenant(), status)
        .await
        .map_err(ApiError::Internal)?;
    if let Some(cause) = registration_cause
        && changed
        && status == "AKTIV"
    {
        let start = alle
            .iter()
            .filter(|component| matches!(component.status.as_str(), "BESTAETIGT" | "AKTIV"))
            .map(|component| component.lieferbeginn)
            .max()
            .ok_or_else(|| {
                ApiError::internal(anyhow::anyhow!(
                    "active contract lacks a confirmed component"
                ))
            })?;
        let ce = events::transition_event(
            tx,
            ctx.tenant(),
            k.vertrag_id,
            start,
            events::PreviousState::PendingActive,
            events::Aktiv {
                vertrag_id: k.vertrag_id,
                lieferbeginn: start.to_string(),
            },
        )
        .await
        .map_err(ApiError::Internal)?;
        let mut ce = ce.extension("causationid", cause);
        if let Some(order) = order {
            ce = ce.extension("correlationid", order.id.to_string());
        }
        mako_service::outbox::enqueue(&mut *tx, &ce)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
    }
    Ok(())
}

// ── CPQ: accepted quotation → contract ───────────────────────────────────────

/// Accept a signed productd quotation and create its framework and site contracts atomically.
/// Redelivery of the same source and event ID returns 200.
#[utoipa::path(
    post,
    path = "/api/v1/webhooks/angebot",
    tag = "inbound",
    request_body(content = serde_json::Value, description = "A CloudEvent, signed with the `angebot_secret` (Standard Webhooks)"),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 201, body = serde_json::Value),
        (status = 400, description = "Not a CloudEvent", body = ApiError),
        (status = 401, description = "The signature does not verify", body = ApiError),
    )
)]
pub async fn angebot(
    Extension(ctx): Extension<Arc<Ctx>>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let signed_id = verify_signature(ctx.cfg.angebot_secret.as_deref(), &headers, &body)?;
    let ce = mako_service::webhook::decode_event(ctx.tenant(), &body)?;

    if ce.get("type").and_then(serde_json::Value::as_str)
        != Some(mako_events::tarif::ANGEBOT_ANGENOMMEN)
    {
        return Err(ApiError::bad_request(format!(
            "expected {}",
            mako_events::tarif::ANGEBOT_ANGENOMMEN
        )));
    }
    let (source, ce_id) = event_identity(&ce, &signed_id)?;
    mako_service::webhook::require_event_source(
        &ce,
        &mako_service::source("productd", ctx.tenant()),
    )?;
    let data = ce
        .get("data")
        .ok_or_else(|| ApiError::bad_request("missing data field"))?;

    if let (Some(subject), Some(id)) = (ce.get("subject"), data.get("angebot_id"))
        && subject != id
    {
        return Err(ApiError::unprocessable("inconsistent offer reference")
            .with_code("event_reference_invalid"));
    }
    let angebot_id: Uuid = data
        .get("angebot_id")
        .and_then(serde_json::Value::as_str)
        .or_else(|| ce.get("subject").and_then(serde_json::Value::as_str))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ApiError::bad_request("invalid or missing angebot_id"))?;

    let mut tx = ctx
        .pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    if !pg::idempotent_event(&mut tx, ctx.tenant(), source, ce_id, &body).await? {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "angebot_id": angebot_id,
                "idempotent_replay": true,
            })),
        ));
    }

    let gewaehlte_variante = data
        .get("gewaehlte_variante")
        .and_then(serde_json::Value::as_i64)
        .and_then(|v| i16::try_from(v).ok());
    let accepted = angebot_bo4e::from_ce_data(data)
        .as_ref()
        .and_then(|a| angebot_bo4e::read_accepted(a, gewaehlte_variante));

    let laufzeit_monate: i32 = accepted
        .as_ref()
        .and_then(|a| a.laufzeit_monate)
        .or_else(|| {
            data.get("laufzeit_monate")
                .and_then(serde_json::Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
        })
        .unwrap_or(12);

    let lieferbeginn = accepted
        .as_ref()
        .and_then(|a| a.lieferbeginn)
        .or_else(|| {
            data.get("lieferbeginn")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| {
                    Date::parse(s, &time::format_description::well_known::Iso8601::DATE).ok()
                })
        })
        .unwrap_or_else(|| domain::naechster_monatserster(mako_fristen::heute()));

    // Contract end dates are inclusive, including for terms shorter than a year.
    let vertragsende = accepted.as_ref().and_then(|a| a.lieferende).or_else(|| {
        (laufzeit_monate > 0)
            .then(|| domain::add_months(lieferbeginn, laufzeit_monate) - time::Duration::days(1))
    });

    let angebotsnummer = accepted
        .as_ref()
        .and_then(|a| a.angebotsnummer.clone())
        .or_else(|| {
            data.get("angebotsnummer")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| angebot_id.to_string());

    let customer_id = resolve_kunde(&mut tx, &ctx, data, angebot_id, &angebotsnummer).await?;

    let rahmen_input = pg::CreateRahmenvertragInput {
        gueltig_von: lieferbeginn,
        gueltig_bis: vertragsende,
        kuendigungsfrist_monate: Some(3),
        // A quotation is a fixed-term commitment; it does not roll over.
        auto_renewal: Some(false),
        renewal_monate: Some(0),
        preisanpassungsformel: None,
        portfolio_rabatt_prozent: rabatt(data, gewaehlte_variante),
        rechnungsstellung: Some("SAMMEL".to_owned()),
        sammelrechnung_intervall: Some("JAEHRLICH".to_owned()),
        erp_rahmenvertrag_id: Some(angebot_id.to_string()),
        angebot_id: Some(angebot_id),
        notizen: Some(format!("CPQ-Angebot {angebotsnummer} angenommen")),
    };
    let rahmenvertrag_id =
        pg::insert_rahmenvertrag(&mut *tx, customer_id, ctx.tenant(), &rahmen_input)
            .await
            .map_err(super::contract_write_error)?;

    // One Versorgungsvertrag per site. The supply points come from the accepted
    // variant when the quotation carried a BO4E `Angebot`; only a quotation
    // that never had one falls back to the flat `positionen` array.
    let sites = collect_sites(data, accepted.as_ref());
    let mut vertrag_ids = Vec::new();
    for (standort, komponenten) in sites {
        if komponenten.is_empty() {
            continue;
        }
        let vv_input = pg::CreateVersorgungsvertragInput {
            rahmenvertrag_id: Some(rahmenvertrag_id),
            kundentyp: "B2B_RLM".to_owned(),
            // The Angebot does not state the § 13 BGB status, and a segment
            // label is not that fact.
            verbraucher: None,
            vertragsart: Some(Vertragsart::Sondervertrag.as_db().to_owned()),
            bundle_code: None,
            vertragsbeginn: lieferbeginn,
            vertragsende,
            kuendigungsfrist_monate: Some(3),
            // A fixed-term quotation is priced for its whole term.
            preisgarantie_bis: vertragsende,
            abrechnungszyklus: None,
            auto_renewal: Some(false),
            renewal_monate: Some(0),
            standort_bezeichnung: Some(standort.clone()),
            standort_adresse: None,
            zahlungsziel_tage: None,
            erp_contract_id: Some(format!("{angebot_id}-{standort}")),
            notizen: None,
            komponenten: komponenten
                .into_iter()
                .map(|k| pg::CreateKomponenteInput {
                    lieferbeginn,
                    lieferende: vertragsende,
                    ..k
                })
                .collect(),
            eog_quelle: None,
        };
        let inserted = pg::insert_versorgungsvertrag_tx(
            &mut tx,
            customer_id,
            ctx.tenant(),
            &ctx.cfg.lf_mp_id,
            &vv_input,
            None,
        )
        .await
        .map_err(super::contract_write_error)?;
        vertrag_ids.push(inserted.id);
    }
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    tracing::info!(
        %angebot_id, %rahmenvertrag_id, sites = vertrag_ids.len(),
        "vertragd: CPQ-Angebot angenommen → Rahmenvertrag und Versorgungsverträge erstellt"
    );
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "rahmenvertrag_id": rahmenvertrag_id,
            "customer_id": customer_id,
            "versorgungsvertrag_ids": vertrag_ids,
        })),
    ))
}

/// The customer the quotation belongs to, creating a prospect when the
/// quotation named none.
async fn resolve_kunde(
    conn: &mut sqlx::PgConnection,
    ctx: &Ctx,
    data: &serde_json::Value,
    angebot_id: Uuid,
    angebotsnummer: &str,
) -> ApiResult<Uuid> {
    let tenant = ctx.tenant();
    if let Some(kid) = data
        .get("customer_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| s.parse::<Uuid>().ok())
    {
        return pg::fetch_kunde(&mut *conn, kid, tenant)
            .await
            .map_err(ApiError::Internal)?
            .map(|k| k.id)
            .ok_or_else(|| ApiError::bad_request("customer_id not found in this tenant"));
    }
    let name = data
        .get("interessent_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Unbekannt")
        .to_owned();
    let contact_email = data
        .get("contact_email")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    // A real BO4E `Geschaeftspartner`, so `fetch_rechnungsempfaenger_by_malo`'s
    // typed read finds it: a CPQ prospect is an organisation, so the name is
    // `organisationsname`, and the contact address rides as a `Kontaktweg`
    // where `outputd` can find it.
    //
    // Built typed and crossed through the outbound gate rather than assembled
    // as JSON. Hand-writing the object meant hand-writing `_typ` on the BO and
    // on the nested COM, and the result went into a `JSONB` column without
    // crossing any gate — the one path in vertragd where an unchecked document
    // reached storage. Serialising the typed value stamps both discriminants
    // and spells every field the way BO4E does.
    let geschaeftspartner = rubo4e::current::Geschaeftspartner {
        organisationsname: Some(name),
        kontaktwege: contact_email.as_ref().map(|mail| {
            vec![rubo4e::current::Kontaktweg {
                kontaktart: Some(rubo4e::current::Kontaktart::EMail),
                kontaktwert: Some(mail.clone()),
                ist_bevorzugter_kontaktweg: Some(true),
                ..Default::default()
            }]
        }),
        ..Default::default()
    };
    mako_markt::bo4e::ensure_conformant(&geschaeftspartner).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!(
            "built a non-conformant Geschaeftspartner: {e}"
        ))
    })?;
    let input = pg::CreateKundeInput {
        kunden_nr: Some(angebotsnummer.to_owned()),
        oidc_sub: None,
        email: contact_email,
        kundentyp: "B2B_SLP".to_owned(),
        // A CPQ quotation is a commercial one; the § 41 Abs. 5 and § 309 Nr. 9
        // consumer rules do not apply to it.
        haushaltskunde: Some(false),
        // `from_built`: the inbound gate answers "is this untrusted JSON the BO
        // it claims", and this one was assembled in Rust and already crossed
        // the *outbound* gate above. `upsert_kunde` serialises it canonically.
        geschaeftspartner: Some(mako_markt::bo4e::Bo4e::from_built(geschaeftspartner)),
        organisations_id: None,
        umsatzsteuer_id: None,
        zahlungsziel_tage: Some(30),
        sepa_erlaubt: Some(false),
        erp_customer_id: Some(angebot_id.to_string()),
        stromwiederverkaeufer: None,
        electricity_reseller_evidence: None,
        // A prospect has agreed to nothing yet; each stays unrecorded.
        zustimmung_sonstige_erechnung: None,
        edi_zustimmung: None,
        edi_extrahierbar: None,
        notizen: Some(format!("Interessent aus CPQ-Angebot {angebotsnummer}")),
    };
    super::kunden::portal_write(
        pg::upsert_kunde(conn, tenant, &input, ctx.cfg.max_identitaeten_per_kunde)
            .await
            .map_err(ApiError::Internal)?,
    )
}

/// Group the accepted supply points by site.
fn collect_sites(
    data: &serde_json::Value,
    accepted: Option<&angebot_bo4e::AcceptedQuotation>,
) -> std::collections::BTreeMap<String, Vec<pg::CreateKomponenteInput>> {
    let mut by_standort: std::collections::BTreeMap<String, Vec<pg::CreateKomponenteInput>> =
        std::collections::BTreeMap::new();
    let placeholder = Date::from_calendar_date(2000, time::Month::January, 1)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH.date());

    if let Some(accepted) = accepted.filter(|a| !a.supply_points.is_empty()) {
        for sp in &accepted.supply_points {
            let (Some(sparte), Some(product_code)) = (sp.sparte.clone(), sp.product_code.clone())
            else {
                continue;
            };
            let standort = sp
                .standort_bezeichnung
                .clone()
                .unwrap_or_else(|| "Hauptstandort".to_owned());
            by_standort
                .entry(standort)
                .or_default()
                .push(pg::CreateKomponenteInput {
                    sparte,
                    malo_id: sp.malo_id.clone(),
                    melo_id: sp.melo_id.clone(),
                    nb_mp_id: sp.nb_mp_id.clone(),
                    bilanzkreis: None,
                    product_code,
                    lieferbeginn: placeholder,
                    lieferende: None,
                    // The offer priced the year; the contract is agreed on the
                    // same figure, and it is what selects a Preisstaffel.
                    jahresverbrauch_kwh: sp.jahresverbrauch_kwh,
                    lieferbeginn_anlass: None,
                    netznutzungsvertrag: None,
                    netznutzung_zahler: None,
                    gemeinderabatt_prozent: None,
                    enfg_grundlage: None,
                    enfg_grund: None,
                    sharing_community_id: None,
                    fulfillment_data: None,
                    sect14a: None,
                    vorversorger: None,
                    kuendigung_beim_vorversorger: None,
                });
        }
        if !by_standort.is_empty() {
            return by_standort;
        }
    }

    for pos in data
        .get("positionen")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let s = |k: &str| {
            pos.get(k)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let (Some(sparte), Some(product_code)) = (s("sparte"), s("product_code")) else {
            continue;
        };
        let standort = s("standort_bezeichnung").unwrap_or_else(|| "Hauptstandort".to_owned());
        by_standort
            .entry(standort)
            .or_default()
            .push(pg::CreateKomponenteInput {
                sparte,
                malo_id: s("malo_id"),
                melo_id: s("melo_id"),
                nb_mp_id: s("nb_mp_id"),
                bilanzkreis: s("bilanzkreis"),
                product_code,
                lieferbeginn: placeholder,
                lieferende: None,
                jahresverbrauch_kwh: pos
                    .get("jahresverbrauch_kwh")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|v| v.parse().ok()),
                lieferbeginn_anlass: None,
                netznutzungsvertrag: None,
                netznutzung_zahler: None,
                gemeinderabatt_prozent: None,
                enfg_grundlage: None,
                enfg_grund: None,
                sharing_community_id: None,
                fulfillment_data: None,
                sect14a: None,
                vorversorger: None,
                kuendigung_beim_vorversorger: None,
            });
    }
    by_standort
}

/// The discount of the accepted variant, when the quotation carried one.
fn rabatt(
    data: &serde_json::Value,
    gewaehlte_variante: Option<i16>,
) -> Option<rust_decimal::Decimal> {
    let idx = usize::try_from(gewaehlte_variante.unwrap_or(0).max(0)).ok()?;
    data.get("varianten")?
        .as_array()?
        .get(idx)?
        .get("rabatt_pct")?
        .as_str()?
        .parse()
        .ok()
}
