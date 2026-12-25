//! ESA Wertebestellung — ESA origination side and MSB-side answers.

use super::*;
use mako_engine::ids::ProcessIdentity;
use mako_wim::esa_wertebestellung::EsaWertebestellungState;

pub(super) fn cmd_esa_werteanfrage_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_esa_werteanfrage(s, p))
}

pub(super) fn cmd_esa_bestellung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_esa_bestellung(s, p))
}

pub(super) fn cmd_esa_stornierung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_esa_stornierung(s, p))
}

pub(super) fn cmd_esa_abbestellung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_esa_abbestellung(s, p))
}

pub(super) fn cmd_wim_wertebestellung_liefern<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_liefern(s, p))
}

pub(super) fn cmd_wim_wertebestellung_anbieten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_anbieten(s, p))
}

pub(super) fn cmd_wim_wertebestellung_anfrage_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_anfrage_ablehnen(s, p))
}

pub(super) fn cmd_wim_wertebestellung_bestellung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_bestellung_beantworten(s, p))
}

pub(super) fn cmd_wim_wertebestellung_stornierung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_stornierung_beantworten(s, p))
}

pub(super) fn cmd_wim_wertebestellung_abbestellung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_wertebestellung_abbestellung_beantworten(s, p))
}

// ── ESA Wertebestellung — ESA origination side ────────────────────────────────
//
// This deployment *is* the ESA. It originates the order handshake and is gated
// by the consent registry: §49 Abs. 2 Nr. 9 MsbG makes the ESA a consent-derived
// role, so it may request a location's values only while it holds a valid
// GDPR-Art.-7 Einwilligung. The gate uses the strict `esa_outbound` perspective
// (a missing consent record is no lawful basis). The Abbestellung (the Art. 7(3)
// revocation path) is deliberately *not* gated — it is the act of stopping.

/// The Lokationsebene a Werteanfrage addresses.
///
/// **The Messprodukt decides it.** REQOTE AHB 1.2 Kap. 4.3 gives `LOC+172` DE 3225
/// four permitted shapes and lets the Marktlokations-ID format (`[950]`) serve
/// *both* the Marktlokation (hint `[502]`) and the Tranche (hint `[504]`) — so
/// an 11-digit identifier is provably ambiguous and no inspection of it can
/// resolve the level.
///
/// Inferring from the length therefore could not reach `Tranche` at all, and
/// `9991 00000 306 4` — a **Pflichtprodukt** BNetzA *Mitteilung Nr. 3* obliges
/// every MSB to serve — is defined for no other level. Every attempt to order
/// it was refused locally by `Bestellgegenstand::validate` before a message was
/// ever rendered.
///
/// The length is still the fallback for the one case the product cannot answer:
/// a code outside Kapitel 4.6, which the workflow's own catalogue check refuses
/// a moment later anyway.
pub(super) fn esa_ebene(
    location: &str,
    messprodukt: &str,
) -> mako_wim::esa_wertebestellung::Lokationsebene {
    use mako_wim::esa_wertebestellung::Lokationsebene;
    mako_wim::esa::ebene_fuer_messprodukt(messprodukt).unwrap_or(match location.len() {
        33 => Lokationsebene::Messlokation,
        11 => Lokationsebene::Marktlokation,
        _ => Lokationsebene::Netzlokation,
    })
}

/// Require a current registry decision before originating an ESA request or order.
pub(super) async fn esa_outbound_consent_gate(
    state: &CommandsApiState,
    esa: &str,
    msb: &str,
    location: &str,
) -> Result<(), DispatchError> {
    use mako_wim::consent::OutboundConsentError;
    let marktd = state.marktd_client.as_ref().ok_or_else(|| {
        DispatchError::MarktdUnavailable("ESA consent requires a configured marktd client".into())
    })?;
    mako_wim::consent::gate_outbound(
        &mako_engine::types::MarktpartnerCode::new(esa),
        &mako_engine::types::MarktpartnerCode::new(msb),
        &mako_engine::types::MaLo::new(location),
        &crate::ingest_dispatcher::MarktdConsentGate { client: marktd },
    )
    .await
    .map_err(|error| match error {
        OutboundConsentError::Denied(reason) => DispatchError::EsaConsentDenied(reason),
        OutboundConsentError::Unavailable(error) => {
            DispatchError::MarktdUnavailable(error.to_string())
        }
    })
}

/// Length of a Zählpunktbezeichnung. The one location identifier whose shape
/// is unambiguous — MaLo-, NeLo- and Tranchen-IDs all share the `[950]`/`[960]`
/// numeric formats (REQOTE AHB 1.2 Kap. 4.3, `LOC+172` DE 3225).
const ZPB_LEN: usize = 33;

/// The first of `keys` the payload carries, as a date.
///
/// Absent is `None`; present and malformed is a refusal naming the key, never
/// `None` — a dropped `zeitraum_bis` reads as an open-ended period and a
/// dropped `beendigung_zum` as „now".
fn date_field(
    payload: &serde_json::Value,
    keys: &[&str],
) -> Result<Option<time::Date>, DispatchError> {
    let Some((key, value)) = keys.iter().find_map(|k| payload.get(*k).map(|v| (*k, v))) else {
        return Ok(None);
    };
    let raw = value.as_str().ok_or_else(|| {
        DispatchError::InvalidPayload(format!("{key} must be an ISO date string"))
    })?;
    mako_service::dates::parse_iso_date(key, raw)
        .map(Some)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))
}

/// Read the ordered Messprodukt, Wunschtermin and Abo mode out of an
/// `esa.werteanfrage.stellen` payload.
///
/// These are the substance of the request, not decoration: the Messprodukt is
/// `SG27 PIA+5` (restricted by REQOTE AHB 1.2 Kap. 4.3 condition `[41]` to Codeliste
/// der Konfigurationen Kapitel 4.6), the Wunschtermin is the `DTM+76` **Muss**,
/// and the Abo mode is the `IMD+7081` **Muss** on the ORDERS that follows.
///
/// `zeitraum_von` doubles as the Wunschtermin: WiM Teil 2 UC 4.1.1 bounds a
/// request to the period the Anschlussnutzer held the location, and that
/// period's start is the earliest the delivery can begin.
fn parse_gegenstand(
    payload: &serde_json::Value,
) -> Result<Box<mako_wim::esa::Bestellgegenstand>, DispatchError> {
    let messprodukt = payload
        .get("messprodukt")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "messprodukt is required — a Messprodukt-Code from the Codeliste der \
                 Konfigurationen 1.4 Kapitel 4.6 (e.g. \"9991 00000 305 6\")"
                    .to_owned(),
            )
        })?;
    let wunschtermin =
        date_field(payload, &["wunschtermin", "zeitraum_von", "von"])?.ok_or_else(|| {
            DispatchError::InvalidPayload(
                "wunschtermin (or zeitraum_von, YYYY-MM-DD) is required — DTM+76 is Muss on \
                 the REQOTE 35003"
                    .to_owned(),
            )
        })?;
    let zeitraum_bis = date_field(payload, &["zeitraum_bis", "bis"])?;
    // `IMD+7081`: a subscription (`Z01`) unless the caller asks for a single
    // transmission. Historical requests are naturally one-shots, but the caller
    // states it — guessing from `zeitraum_bis` would silently change which
    // termination path applies (Stornierung vs Abbestellung).
    let abonnement = match payload.get("abonnement").and_then(|v| v.as_str()) {
        None => mako_wim::esa::Abonnement::StartAbo,
        Some(code) => mako_wim::esa::Abonnement::from_imd_code(code)
            .or(match code {
                "abo" | "start_abo" => Some(mako_wim::esa::Abonnement::StartAbo),
                "einmalig" | "ohne_abo" => Some(mako_wim::esa::Abonnement::OhneAbo),
                _ => None,
            })
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "abonnement {code:?} is not an IMD DE 7081 code (Z01 Start Abo, \
                     Z03 ohne Abo)"
                ))
            })?,
    };
    let smgw = match payload.get("smgw").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!("smgw target is malformed: {e}"))
        })?),
    };
    Ok(Box::new(mako_wim::esa::Bestellgegenstand {
        messprodukt: mako_wim::esa::normalize_code(messprodukt),
        wunschtermin,
        zeitraum_bis,
        abonnement,
        smgw,
    }))
}

/// The sender’s SG14 contact on a Werteanfrage or Angebot.
fn parse_ansprechpartner(
    payload: &serde_json::Value,
) -> Result<mako_wim::esa_wertebestellung::Ansprechpartner, DispatchError> {
    let field = |key: &str| {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!("{key} is required for the SG14 contact"))
            })
    };
    let name = field("contact")?.to_owned();
    let address = field("contact_comm")?;
    edi_energy::builders::contact_channel(address)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    Ok(mako_wim::esa_wertebestellung::Ansprechpartner {
        name,
        kommunikation: address.to_owned(),
    })
}

/// How a Werteanfrage's MSB is determined — decided purely from the payload.
#[derive(Debug, PartialEq, Eq)]
enum MsbResolution {
    /// An explicit `msb_mp_id` was supplied — direct address.
    Explicit(String),
    /// Resolve from the per-Messlokation dated MSB timeline for the given period.
    FromTimeline {
        melo: String,
        von: time::Date,
        bis: Option<time::Date>,
    },
}

/// Pure decision (no I/O): how should the Werteanfrage's MSB be determined?
///
/// An explicit `msb_mp_id` wins (direct address). Otherwise — the `WiM` Teil 2
/// UC 4.1.1 **historical** Werteanfrage — the MSB is resolved from marktd's
/// per-Messlokation dated timeline for the requested period. The Messlokation comes from
/// `melo_id`, or from the location itself when it is a Messlokation (33-char ZPB);
/// the period start from `zeitraum_von` (alias `von`), the optional end from
/// `zeitraum_bis` (alias `bis`).
fn plan_werteanfrage_msb(
    payload: &serde_json::Value,
    location: &str,
) -> Result<MsbResolution, DispatchError> {
    if let Some(explicit) = payload.get("msb_mp_id").and_then(|v| v.as_str()) {
        return Ok(MsbResolution::Explicit(explicit.to_owned()));
    }
    let melo = payload
        .get("melo_id")
        .and_then(|v| v.as_str())
        .or_else(|| (location.len() == ZPB_LEN).then_some(location))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "melo_id is required to resolve the responsible MSB from the timeline".to_owned(),
            )
        })?
        .to_owned();
    let von = date_field(payload, &["zeitraum_von", "von"])?.ok_or_else(|| {
        DispatchError::InvalidPayload(
            "zeitraum_von (period start, YYYY-MM-DD) is required to resolve the MSB for a \
                 historical Werteanfrage"
                .to_owned(),
        )
    })?;
    let bis = date_field(payload, &["zeitraum_bis", "bis"])?;
    Ok(MsbResolution::FromTimeline { melo, von, bis })
}

/// Resolve the Messstellenbetreiber a Werteanfrage is addressed to, doing the
/// marktd timeline I/O for the [`MsbResolution::FromTimeline`] case.
///
/// Resolves at the **start** of the requested period so a request for a past
/// interval reaches the MSB that operated the Messlokation then rather than
/// today's MSB. When `bis` is supplied and the timeline shows a different MSB at
/// the end, the interval spans an MSB change and the caller must split the
/// Werteanfrage per MSB period — resolving to a single MSB would silently
/// mis-address part of the request.
async fn resolve_werteanfrage_msb(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    location: &str,
) -> Result<String, DispatchError> {
    let (melo, von, bis) = match plan_werteanfrage_msb(payload, location)? {
        MsbResolution::Explicit(msb) => return Ok(msb),
        MsbResolution::FromTimeline { melo, von, bis } => (melo, von, bis),
    };
    let marktd = state.marktd_client.as_ref().ok_or_else(|| {
        DispatchError::MarktdUnavailable(
            "MSB resolution requires a configured marktd client".into(),
        )
    })?;
    let msb = marktd
        .get_melo_msb_at(&melo, von)
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(format!("MSB timeline lookup failed: {e}")))?
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("no MSB on record for MeLo {melo} at {von}"))
        })?;
    if let Some(bis) = bis {
        let msb_at_bis = marktd.get_melo_msb_at(&melo, bis).await.map_err(|e| {
            DispatchError::MarktdUnavailable(format!("MSB timeline lookup failed: {e}"))
        })?;
        if msb_at_bis.as_deref() != Some(msb.as_str()) {
            return Err(DispatchError::InvalidPayload(format!(
                "the requested period {von}..={bis} spans an MSB change for MeLo {melo} (start MSB \
                 {msb}, end MSB {}); split the Werteanfrage per MSB period",
                msb_at_bis.as_deref().unwrap_or("none")
            )));
        }
    }
    Ok(msb)
}

/// `esa.werteanfrage.stellen` — originate REQOTE 35003 (UC 4.1 Nr. 1).
pub(super) async fn dispatch_esa_werteanfrage(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let location = payload
        .get("malo_id")
        .or_else(|| payload.get("lokations_id"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| DispatchError::InvalidPayload("malo_id is required".to_owned()))?
        .to_owned();
    // Parse (and thereby validate) the order before any I/O — a Messprodukt
    // outside Kapitel 4.6 is not orderable by this Marktrolle at all.
    let gegenstand = parse_gegenstand(payload)?;
    let ansprechpartner = parse_ansprechpartner(payload)?;
    // The product names the level; the identifier cannot (a MaLo-ID and a
    // Tranchen-ID have the same shape).
    let ebene = esa_ebene(&location, &gegenstand.messprodukt);
    let msb = resolve_werteanfrage_msb(state, payload, &location).await?;
    let esa = state.own_mp_id(&["ESA"], "")?;

    esa_outbound_consent_gate(state, &esa, &msb, &location).await?;

    // Duplicate guard, keyed on the (location, Messprodukt) pair: several
    // Kapitel-4.6 products exist for the same Marktlokation and an ESA may
    // subscribe to more than one. An order that was cancelled, ended or refused
    // is terminal, so the ESA may place a new one for the same pair.
    let subscription_key = mako_wim::esa::business_key(&location, &gegenstand.messprodukt);
    let occupancy =
        find_occupying_process::<mako_wim::esa_wertebestellung::EsaWertebestellungWorkflow>(
            state,
            &subscription_key,
            mako_wim::esa_wertebestellung::WORKFLOW_NAME,
        )
        .await?;
    if let Some(dup_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: location,
        });
    }

    // Both the offer and the refusal echo the request document number in RFF+AAV.
    let message_ref =
        crate::edifact_renderer::msg_ref_from_uuid(&format!("ESAWA{}", uuid::Uuid::new_v4()));
    let document_number = uuid::Uuid::new_v4().simple().to_string();
    let anfrage_key = crate::orchestrator::market_reference::esa_request_key(
        &esa,
        &msb,
        &location,
        &document_number,
    );
    let message_ref = MessageRef::new(message_ref);
    let domain_cmd = mako_wim::esa_wertebestellung::EsaWertebestellungCommand::SendWerteanfrage {
        esa: MarktpartnerCode::new(esa),
        msb: MarktpartnerCode::new(msb),
        ebene,
        lokations_id: location.clone(),
        gegenstand,
        document_number,
        message_ref,
        // ÜT of the outbound REQOTE — resolved here so the pure workflow anchors
        // the 5-WT Angebot window on an instant that survives a retry.
        gesendet_am: time::OffsetDateTime::now_utc(),
        ansprechpartner,
    };

    let workflow_id = WorkflowId::new(
        mako_wim::esa_wertebestellung::WORKFLOW_NAME,
        latest_format_version(),
    );
    // Indexed under the subscription, the location *and* the REQOTE's
    // Belegnummer, in the spawn's own write. Only the opening REQOTE is keyed on
    // a location (`ZO-T17`); every answer from the QUOTES onwards references a
    // Belegnummer instead, so a process missing that key is one no later
    // message can reach.
    let process_id = spawn_process::<mako_wim::esa_wertebestellung::EsaWertebestellungWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[],
        &[
            subscription_key.as_str(),
            location.as_str(),
            anfrage_key.as_str(),
        ],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// A misspelled Messprodukt must never widen a stop to every subscription.
fn subscription_location(
    payload: &serde_json::Value,
    terms: &[&str],
) -> Result<String, DispatchError> {
    validate_location_fields(payload, terms)?;
    extract_esa_location(payload)
}

/// `esa.bestellung.beauftragen` — originate ORDERS 17007 (UC 4.1 Nr. 3).
pub(super) async fn dispatch_esa_bestellung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let location = subscription_location(payload, &["msb_mp_id"])?;
    use mako_wim::esa_wertebestellung::{EsaWertebestellungWorkflow, WORKFLOW_NAME};
    let business_key = esa_process_key(payload, &location)?;
    let _guard = esa_order_lock(state, &location).await;
    let mut matches = esa_subscriptions(state, payload, &location, &business_key).await?;
    if matches.len() > 1 {
        return Err(DispatchError::AmbiguousProcess {
            business_key,
            candidates: matches.iter().map(|(id, _)| id.process_id).collect(),
        });
    }
    let (identity, current) = matches.pop().ok_or(DispatchError::ProcessNotFound {
        business_key,
        workflow_name: WORKFLOW_NAME,
    })?;
    let offer = current
        .data()
        .ok_or_else(|| DispatchError::InvalidPayload("missing ESA request".into()))?;
    esa_outbound_consent_gate(
        state,
        offer.esa.as_str(),
        offer.msb.as_str(),
        &offer.lokations_id,
    )
    .await?;
    // The Belegnummer must equal the wire UNH reference the renderer emits: the
    // MSB's ORDRSP 19011/19012 echoes it in `RFF+ON` (`ZG-T14`), and a later
    // ORDCHG Stornierung references it in `RFF+ON` too (`ZG-T51`).
    let message_ref =
        crate::edifact_renderer::msg_ref_from_uuid(&format!("ESABE{}", uuid::Uuid::new_v4()));
    // ÜT of the outbound ORDERS — pinned once, here, so the Bindungsfrist test
    // and the 2-WT answer window inside the pure workflow survive a retry.
    let gesendet_am = time::OffsetDateTime::now_utc();
    dispatch_to_identity::<EsaWertebestellungWorkflow, _>(
        state,
        identity,
        &[crate::orchestrator::market_reference::esa_document_key(
            offer.esa.as_str(),
            offer.msb.as_str(),
            17007,
            &message_ref,
        )
        .as_str()],
        || mako_wim::esa_wertebestellung::EsaWertebestellungCommand::SendBestellung {
            message_ref: MessageRef::new(message_ref.clone()),
            gesendet_am,
        },
    )
    .await
}

/// `esa.stornierung.beauftragen` — originate ORDCHG 39002 (UC 4.1 Nr. 5).
pub(super) async fn dispatch_esa_stornierung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let location = subscription_location(payload, &["msb_mp_id"])?;
    let process_key = esa_process_key(payload, &location)?;
    let _guard = esa_order_lock(state, &location).await;
    let message_ref =
        crate::edifact_renderer::msg_ref_from_uuid(&format!("ESAST{}", uuid::Uuid::new_v4()));
    // ÜT of the outbound ORDCHG — pinned once so the 2-WT answer window the pure
    // workflow arms is the same on every attempt.
    let gesendet_am = time::OffsetDateTime::now_utc();
    use mako_wim::esa_wertebestellung::{EsaWertebestellungWorkflow, WORKFLOW_NAME};
    let mut matches = esa_subscriptions(state, payload, &location, &process_key).await?;
    if matches.len() > 1 {
        return Err(DispatchError::AmbiguousProcess {
            business_key: process_key,
            candidates: matches.iter().map(|(id, _)| id.process_id).collect(),
        });
    }
    let (identity, subscription) = matches.pop().ok_or(DispatchError::ProcessNotFound {
        business_key: process_key,
        workflow_name: WORKFLOW_NAME,
    })?;
    let data = subscription
        .data()
        .ok_or_else(|| DispatchError::InvalidPayload("missing ESA order".into()))?;
    let key = crate::orchestrator::market_reference::esa_document_key(
        data.esa.as_str(),
        data.msb.as_str(),
        39002,
        &message_ref,
    );
    dispatch_to_identity::<EsaWertebestellungWorkflow, _>(state, identity, &[&key], || {
        mako_wim::esa_wertebestellung::EsaWertebestellungCommand::SendStornierung {
            message_ref: MessageRef::new(message_ref.clone()),
            gesendet_am,
        }
    })
    .await
}

/// Deliver Typ-2 values only for the addressed, confirmed ORDERS document.
pub(super) async fn dispatch_wim_wertebestellung_liefern(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_target_fields(payload, &["reads"])?;
    let (identity, current, document) = esa_answer_target(state, payload).await?;
    if current
        .data()
        .and_then(|data| data.bestellung_ref.as_deref())
        != Some(document.as_str())
    {
        return Err(DispatchError::InvalidPayload(
            "request_document does not identify this Bestellung".into(),
        ));
    }
    let reads = payload
        .get("reads")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if reads.as_array().is_none_or(Vec::is_empty) {
        return Err(DispatchError::InvalidPayload(
            "reads must be a non-empty array of interval values".to_owned(),
        ));
    }
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[],
        move || mako_wim::wertebestellung::WertebestellungCommand::LiefereWerte {
            message_ref: MessageRef::new(format!("ESA-WERTE-{}", uuid::Uuid::new_v4())),
            reads,
        },
    )
    .await
}

// ── MSB-side Wertebestellung answers (drive the MSB half of the handshake) ─────
//
// The ESA originates via the `esa.*` commands; these let an MSB deployment
// answer, so a self-contained loopback (mako as both roles) can run end to end.
// Each resumes the MSB-side `wim-wertebestellung` process for the MaLo.

pub(super) fn esa_answer_reason(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("reason")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Select the one original REQOTE that this MSB still owes a quotation.
async fn received_esa_request(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<(ProcessIdentity, String, String), DispatchError> {
    let (identity, current, document) = esa_answer_target(state, payload).await?;
    if let mako_wim::wertebestellung::WertebestellungState::AnfrageEingegangen(data) =
        current.offen()
        && data.anfrage_ref.as_deref() == Some(document.as_str())
    {
        return Ok((identity, data.esa.as_str().into(), data.msb.as_str().into()));
    }
    Err(DispatchError::InvalidPayload(
        "the decision must name the pending REQOTE document".into(),
    ))
}

fn validate_decision_fields(
    payload: &serde_json::Value,
    terms: &[&str],
) -> Result<(), DispatchError> {
    if payload.get("reason").is_some_and(|v| !v.is_string())
        || payload.get("auto_stp").is_some_and(|v| !v.is_boolean())
    {
        return Err(DispatchError::InvalidPayload(
            "invalid ESA decision metadata".into(),
        ));
    }
    let mut allowed = terms.to_vec();
    allowed.extend(["auto_stp", "reason"]);
    validate_target_fields(payload, &allowed)
}

fn validate_target_fields(
    payload: &serde_json::Value,
    terms: &[&str],
) -> Result<(), DispatchError> {
    let mut allowed = terms.to_vec();
    allowed.extend(["process_id", "request_document"]);
    validate_location_fields(payload, &allowed)
}

fn validate_location_fields(
    payload: &serde_json::Value,
    terms: &[&str],
) -> Result<(), DispatchError> {
    let invalid = |msg: &str| DispatchError::InvalidPayload(msg.to_owned());
    let fields = payload
        .as_object()
        .ok_or_else(|| invalid("expected an ESA decision"))?;
    let mut location = false;
    for key in fields.keys() {
        match key.as_str() {
            "esa_mp_id" | "messprodukt" => {}
            "malo_id" | "melo_id" | "lokations_id" if !location => location = true,
            "malo_id" | "melo_id" | "lokations_id" => {
                return Err(invalid("supply only one ESA location"));
            }
            field if terms.contains(&field) => {}
            _ => {
                return Err(invalid(&format!(
                    "unknown or invalid ESA decision field: {key}"
                )));
            }
        }
    }
    Ok(())
}

fn offer_instant(
    payload: &serde_json::Value,
    key: &str,
) -> Result<Option<time::OffsetDateTime>, DispatchError> {
    payload
        .get(key)
        .map(|v| {
            v.as_str()
                .and_then(|s| {
                    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(format!("{key} must be an RFC 3339 timestamp"))
                })
        })
        .transpose()
}

/// Send QUOTES 15003 for the received request. Currency defaults to EUR and validity to 14 days.
pub(super) async fn dispatch_wim_wertebestellung_anbieten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_decision_fields(
        payload,
        &[
            "bindungsfrist_tage",
            "fruehester_start",
            "contact",
            "contact_comm",
            "preise",
            "obis",
            "waehrung",
            "currency",
        ],
    )?;
    let (identity, esa, msb) = received_esa_request(state, payload).await?;
    // DTM+273 is a duration from the send instant. Pin it before workflow replay.
    let gesendet_am = time::OffsetDateTime::now_utc();
    let bindungsfrist_tage = match payload.get("bindungsfrist_tage") {
        None => std::num::NonZeroU32::new(14).expect("positive default"),
        Some(days) => serde_json::from_value(days.clone()).map_err(|_| {
            DispatchError::InvalidPayload(
                "bindungsfrist_tage must be a positive whole number".into(),
            )
        })?,
    };
    let fruehester_start = offer_instant(payload, "fruehester_start")?;
    let angebot = parse_angebot(payload)?;
    let ansprechpartner = parse_ansprechpartner(payload)?;
    // The ESA's order echoes the offer's BGM in RFF+AAG.
    let message_ref =
        crate::edifact_renderer::msg_ref_from_uuid(&format!("MSBANG{}", uuid::Uuid::new_v4()));
    let document_number = uuid::Uuid::new_v4().simple().to_string();
    let key = crate::orchestrator::market_reference::esa_document_key(
        &esa,
        &msb,
        15003,
        &document_number,
    );
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[key.as_str()],
        move || mako_wim::wertebestellung::WertebestellungCommand::SendAngebot {
            ansprechpartner,
            document_number,
            message_ref: MessageRef::new(message_ref),
            bindungsfrist_tage,
            fruehester_start,
            angebot,
            gesendet_am,
        },
    )
    .await
}

/// Read the commercial terms of a `wim.wertebestellung.anbieten` payload.
///
/// The price type comes from the Artikel-ID's own last two digits when the
/// caller does not state one: Codeliste Artikelnummern 5.6 ends a
/// Messprodukt-Artikel-ID in `01` (Einrichtung), `02` (Betrieb) or `03`
/// (Transaktion), which is what QUOTES AHB 1.1a conditions `[83]`–`[85]` key
/// `PRI` DE 5387 on. Deriving it keeps the two from contradicting each other.
fn parse_angebot(
    payload: &serde_json::Value,
) -> Result<Box<mako_wim::esa::Angebot>, DispatchError> {
    use mako_wim::esa::{Angebot, Preisposition, Preistyp};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Price {
        artikel_id: String,
        betrag: String,
        art: Option<String>,
        einheit: Option<String>,
    }
    let invalid = |msg: &str| DispatchError::InvalidPayload(msg.to_owned());
    let obis_kennzahlen: Vec<String> = payload
        .get("obis")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| invalid(&format!("obis: {e}")))?
        .unwrap_or_default();
    if obis_kennzahlen
        .iter()
        .any(|id| rubo4e::identifiers::ObisCode::new(id).is_err())
    {
        return Err(invalid("obis requires valid OBIS codes"));
    }
    let currency = match (payload.get("waehrung"), payload.get("currency")) {
        (None, None) => "EUR",
        (Some(v), None) | (None, Some(v)) => v
            .as_str()
            .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase()))
            .ok_or_else(|| invalid("waehrung requires a three-letter currency code"))?,
        _ => return Err(invalid("supply only one currency")),
    };
    let entries: Vec<Price> = serde_json::from_value(payload["preise"].clone())
        .map_err(|e| invalid(&format!("preise: {e}")))?;
    let mut preise = Vec::new();
    for Price {
        artikel_id,
        betrag,
        art,
        einheit,
    } in entries
    {
        if betrag.contains('_') || rust_decimal::Decimal::from_str_exact(&betrag).is_err() {
            return Err(invalid("preise[].betrag requires an exact decimal string"));
        }
        let preistyp = Preistyp::from_article(&artikel_id).ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "Artikel-ID {artikel_id:?} requires a price suffix of 01, 02 or 03"
            ))
        })?;
        if art
            .as_deref()
            .is_some_and(|code| code != preistyp.pri_code())
            || einheit
                .as_deref()
                .is_some_and(|unit| unit != preistyp.unit())
        {
            return Err(DispatchError::InvalidPayload(format!(
                "Artikel-ID {artikel_id:?} requires {} per {}",
                preistyp.pri_code(),
                preistyp.unit()
            )));
        }
        let einheit = preistyp.unit().to_owned();
        preise.push(Preisposition {
            artikel_id,
            preistyp,
            betrag,
            einheit,
        });
    }

    if preise.is_empty() {
        return Err(DispatchError::InvalidPayload(
            "a quoted article requires a price".into(),
        ));
    }

    Ok(Box::new(Angebot {
        waehrung: Some(currency.to_owned()),
        preise,
        obis_kennzahlen,
        // `DTM+279` is stated on the wire by the renderer, not tracked here.
        einrichtung_bis: None,
    }))
}

/// `wim.wertebestellung.anfrage-ablehnen` — MSB refuses the Werteanfrage
/// with IFTSTA 21033 and its E_0252 code.
pub(super) async fn dispatch_wim_wertebestellung_anfrage_ablehnen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_decision_fields(payload, &["antwort_code"])?;
    let (identity, _, _) = received_esa_request(state, payload).await?;
    let antwort_code = esa_antwort_code(payload, mako_pruefung::codes::EBD_ESA_ANFRAGE)?;
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[],
        move || mako_wim::wertebestellung::WertebestellungCommand::RejectAnfrage { antwort_code },
    )
    .await
}

/// Read the `AJT` DE 4465 Antwortcode an MSB answer command must carry.
///
/// The ESA answers are ORDRSP, where `SG2 AJT` is **Muss** and its code must
/// sit in the named EBD's Zustimmungs- or Ablehnungs-Cluster (ORDRSP AHB 1.1b
/// Kap. 4.15, conditions `[17]`/`[18]`). The **cluster picks the answer PID**, so there is
/// no separate `accept: bool` beside it — the two could disagree, and an answer
/// to the market is a binding statement.
///
/// Run [`mako_pruefung::esa::wertebestellung`] to obtain the code from the process facts.
fn esa_antwort_code(payload: &serde_json::Value, tree: &str) -> Result<String, DispatchError> {
    payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "antwort_code is required — a code published by {tree}"
            ))
        })
}

/// Resolve an operator decision using the issuing ESA and the process named by its notification.
async fn esa_answer_target(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<
    (
        ProcessIdentity,
        mako_wim::wertebestellung::WertebestellungState,
        String,
    ),
    DispatchError,
> {
    use mako_wim::wertebestellung::{WORKFLOW_NAME, WimWertebestellungWorkflow};
    let text = |field: &str| {
        payload[field]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!("{field} is required for an ESA answer"))
            })
    };
    let process_id =
        serde_json::from_value::<ProcessId>(payload["process_id"].clone()).map_err(|_| {
            DispatchError::InvalidPayload("a valid process_id is required for an ESA answer".into())
        })?;
    let document = text("request_document")?.to_owned();
    let location = extract_esa_location(payload)?;
    let esa = text("esa_mp_id")?;
    let msb = state.own_mp_id(&["MSB"], "")?;
    let key = esa_process_key(payload, &location)?;
    let id = find_correlated_identity(state, &key, WORKFLOW_NAME, Some(process_id)).await?;
    let process = mako_engine::process::Process::<WimWertebestellungWorkflow, _>::from_identity(
        state.store.clone(),
        id.clone(),
    );
    let current = process.state().await?;
    if !current.data().is_some_and(|d| {
        d.esa.as_str() == esa
            && d.msb.as_str() == msb
            && d.lokations_id == location
            && (key == location
                || key == mako_wim::esa::business_key(&location, &d.gegenstand.messprodukt))
    }) {
        return Err(DispatchError::InvalidPayload(
            "ESA decision does not address the participants and location of this process".into(),
        ));
    }
    Ok((id, current, document))
}

/// `wim.wertebestellung.bestellung-beantworten` — MSB answers the Bestellung
/// (ORDRSP 19011/19012, UC 4.1 Nr. 4).
///
/// `antwort_code` is required and comes from `E_0256`
/// ([`mako_pruefung::esa::wertebestellung::pruefe_bestellung`]); its Cluster decides
/// whether the answer rides 19011 or 19012.
pub(super) async fn dispatch_wim_wertebestellung_bestellung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_decision_fields(payload, &["antwort_code"])?;
    let (identity, _, request_document) = esa_answer_target(state, payload).await?;
    let antwort_code = esa_antwort_code(payload, mako_pruefung::codes::EBD_ESA_BESTELLUNG)?;
    let reason = esa_answer_reason(payload);
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[],
        move || mako_wim::wertebestellung::WertebestellungCommand::AnswerBestellung {
            request_document,
            antwort_code,
            message_ref: MessageRef::new(format!("MSB-RSP-{}", uuid::Uuid::new_v4())),
            reason,
        },
    )
    .await
}

/// `wim.wertebestellung.stornierung-beantworten` — MSB answers the Stornierung
/// (ORDRSP 19013/19014, UC 4.1 Nr. 6). Code from `E_0257`.
pub(super) async fn dispatch_wim_wertebestellung_stornierung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_decision_fields(payload, &["antwort_code"])?;
    let (identity, _, request_document) = esa_answer_target(state, payload).await?;
    let antwort_code = esa_antwort_code(payload, mako_pruefung::codes::EBD_ESA_STORNIERUNG)?;
    let reason = esa_answer_reason(payload);
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[],
        move || mako_wim::wertebestellung::WertebestellungCommand::AnswerStornierung {
            request_document,
            antwort_code,
            message_ref: MessageRef::new(format!("MSB-STO-{}", uuid::Uuid::new_v4())),
            reason,
        },
    )
    .await
}

/// `wim.wertebestellung.abbestellung-beantworten` — MSB answers the
/// Abbestellung (ORDRSP 19011/19012, UC 4.3 Nr. 2). Code from `E_0254`.
///
/// Not "bestätigen": `E_0254` publishes four refusals, and one of them (`A01`,
/// „es handelte sich um eine einmalige Übermittlung") is the normal answer to
/// an ESA that used the wrong termination path.
pub(super) async fn dispatch_wim_wertebestellung_abbestellung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    validate_decision_fields(payload, &["antwort_code"])?;
    let (identity, _, request_document) = esa_answer_target(state, payload).await?;
    let antwort_code = esa_antwort_code(payload, mako_pruefung::codes::EBD_ESA_BEENDIGUNG)?;
    let reason = esa_answer_reason(payload);
    dispatch_to_identity::<mako_wim::wertebestellung::WimWertebestellungWorkflow, _>(
        state,
        identity,
        &[],
        move || mako_wim::wertebestellung::WertebestellungCommand::AnswerAbbestellung {
            request_document,
            antwort_code,
            message_ref: MessageRef::new(format!("MSB-ABB-{}", uuid::Uuid::new_v4())),
            reason,
        },
    )
    .await
}

/// Stop every addressed subscription, including one-shot orders that require Stornierung.
pub(super) async fn dispatch_esa_abbestellung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let location = subscription_location(
        payload,
        &[
            "grund",
            "einwilligung_id",
            "beendigung_zum",
            "ausfuehrungsdatum",
        ],
    )?;
    if payload
        .get("grund")
        .is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(DispatchError::InvalidPayload(
            "grund must be a non-empty string".into(),
        ));
    }
    if payload.get("beendigung_zum").is_some() && payload.get("ausfuehrungsdatum").is_some() {
        return Err(DispatchError::InvalidPayload(
            "supply only one stop date".into(),
        ));
    }
    let grund = payload
        .get("grund")
        .and_then(|v| v.as_str())
        .unwrap_or("einwilligung_widerrufen")
        .to_owned();
    // `DTM+203` Ausführungsdatum is **Muss** on the 17008 and states when
    // delivery is to stop. A Widerruf stops it as soon as the market allows,
    // but a planned end — the service contract running out at month end — is a
    // date the caller has to be able to name.
    let beendigung_zum = date_field(payload, &["beendigung_zum", "ausfuehrungsdatum"])?
        .map_or_else(time::OffsetDateTime::now_utc, |d| d.midnight().assume_utc());

    use mako_wim::esa_wertebestellung::{
        EsaWertebestellungState as S, EsaWertebestellungWorkflow, WORKFLOW_NAME,
    };
    let business_key = esa_process_key(payload, &location)?;
    let _guard = esa_order_lock(state, &location).await;
    let subscriptions = esa_subscriptions(state, payload, &location, &business_key).await?;
    let mut outcome = None;
    let mut pending = false;
    for (identity, subscription) in subscriptions {
        let data = match subscription.offen() {
            S::Beliefert(data) => data,
            S::BestellungGesendet(_) => {
                // A stop can only be sent once the MSB confirms the order.
                pending = true;
                continue;
            }
            S::StornierungGesendet(_) | S::AbbestellungGesendet(_) => {
                outcome.get_or_insert(DispatchOutcome::Dispatched {
                    process_id: identity.process_id,
                });
                continue;
            }
            _ => continue,
        };
        let message_ref =
            crate::edifact_renderer::msg_ref_from_uuid(&format!("ESAAB{}", uuid::Uuid::new_v4()));
        let grund = grund.clone();
        let ist_abo = data.gegenstand.abonnement.ist_abo();
        let index = crate::orchestrator::market_reference::esa_document_key(
            data.esa.as_str(),
            data.msb.as_str(),
            if ist_abo { 17008 } else { 39002 },
            &message_ref,
        );
        let gesendet_am = time::OffsetDateTime::now_utc();
        let process_id = identity.process_id;
        let result = dispatch_to_identity::<EsaWertebestellungWorkflow, _>(
            state,
            identity,
            &[index.as_str()],
            move || {
                if ist_abo {
                    mako_wim::esa_wertebestellung::EsaWertebestellungCommand::SendAbbestellung {
                        message_ref: MessageRef::new(message_ref),
                        beendigung_zum,
                        grund,
                        gesendet_am,
                    }
                } else {
                    mako_wim::esa_wertebestellung::EsaWertebestellungCommand::SendStornierung {
                        message_ref: MessageRef::new(message_ref),
                        gesendet_am,
                    }
                }
            },
        )
        .await;
        match result {
            Ok(sent) => {
                outcome.get_or_insert(sent);
            }
            Err(DispatchError::Geprobt) => return Err(DispatchError::Geprobt),
            Err(error) => {
                tracing::warn!(%process_id, ?error, "ESA withdrawal remains pending");
                pending = true;
            }
        }
    }
    if pending {
        return Err(DispatchError::EsaStopPending);
    }
    outcome.ok_or(DispatchError::ProcessNotFound {
        business_key,
        workflow_name: WORKFLOW_NAME,
    })
}

/// A withdrawal must see an order whose consent lookup already started.
async fn esa_order_lock(
    state: &CommandsApiState,
    location: &str,
) -> tokio::sync::OwnedMutexGuard<()> {
    crate::ingest_dispatcher::business_key_locks()
        .acquire(&format!("esa-order-stop:{}:{location}", state.tenant_id))
        .await
}

/// Select live ESA processes by their recorded parties and location, including on retry.
async fn esa_subscriptions(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    location: &str,
    key: &str,
) -> Result<Vec<(ProcessIdentity, EsaWertebestellungState)>, DispatchError> {
    use mako_engine::workflow::OccupiesBusinessKey as _;
    use mako_wim::esa_wertebestellung::{EsaWertebestellungWorkflow, WORKFLOW_NAME};
    let esa = state.own_mp_id(&["ESA"], "")?;
    let mut subscriptions = Vec::new();
    if payload
        .get("esa_mp_id")
        .is_some_and(|id| id.as_str() != Some(&esa))
    {
        return Ok(subscriptions);
    }
    for identity in state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, key)
        .await?
    {
        if identity.workflow_id.name.as_ref() != WORKFLOW_NAME {
            continue;
        }
        let process = mako_engine::process::Process::<EsaWertebestellungWorkflow, _>::from_identity(
            Arc::clone(&state.store),
            identity.clone(),
        );
        let current = process.state().await?;
        if current.occupies_business_key()
            && current.data().is_some_and(|data| {
                data.esa.as_str() == esa
                    && data.lokations_id == location
                    && (key == location
                        || key
                            == mako_wim::esa::business_key(location, &data.gegenstand.messprodukt))
            })
        {
            if payload
                .get("msb_mp_id")
                .is_some_and(|id| id.as_str() != current.data().map(|d| d.msb.as_str()))
            {
                return Err(DispatchError::InvalidPayload(
                    "msb_mp_id does not match the request".into(),
                ));
            }
            subscriptions.push((identity, current));
        }
    }
    Ok(subscriptions)
}

/// The process key an ESA follow-up command targets.
///
/// A subscription is the (Meldepunkt, Messprodukt) pair, so a location alone is
/// ambiguous once an ESA holds more than one product at a location. Supplying
/// `messprodukt` addresses one of them; omitting it keeps the plain location
/// key, which is unambiguous while only one subscription exists there.
pub(super) fn esa_process_key(
    payload: &serde_json::Value,
    location: &str,
) -> Result<String, DispatchError> {
    match payload.get("messprodukt") {
        None => Ok(location.to_owned()),
        Some(value) => {
            let code = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "messprodukt must be a non-empty product code".into(),
                    )
                })?;
            Ok(mako_wim::esa::business_key(location, code))
        }
    }
}

/// Extract the location (MaLo/MeLo/NeLo) an ESA follow-up command targets.
pub(super) fn extract_esa_location(payload: &serde_json::Value) -> Result<String, DispatchError> {
    payload
        .get("malo_id")
        .or_else(|| payload.get("melo_id"))
        .or_else(|| payload.get("lokations_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| DispatchError::InvalidPayload("malo_id is required".to_owned()))
}

#[cfg(test)]
mod werteanfrage_msb_tests {
    use serde_json::json;

    use super::{MsbResolution, parse_ansprechpartner, plan_werteanfrage_msb};
    use crate::orchestrator::commands_api::types::DispatchError;

    const MALO: &str = "51238696012"; // 11 chars → Marktlokation
    const MELO: &str = "DE0001234567890123456789012345678"; // 33 chars → Messlokation

    fn date(s: &str) -> time::Date {
        time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT).unwrap()
    }

    /// One Ansprechpartner is a name and its address together; half of one is
    /// refused, not completed with the deployment default.
    #[test]
    fn half_an_ansprechpartner_is_refused() {
        let both =
            json!({ "contact": "Acme ESA Service", "contact_comm": "mako@acme-esa.example" });
        let a = parse_ansprechpartner(&both).expect("both given");
        assert_eq!(
            (a.name.as_str(), a.kommunikation.as_str()),
            ("Acme ESA Service", "mako@acme-esa.example")
        );
        assert!(parse_ansprechpartner(&json!({})).is_err());
        for half in [
            json!({"contact":"Service", "contact_comm":"9900357000004"}),
            json!({ "contact": "Acme ESA Service" }),
            json!({ "contact_comm": "mako@acme-esa.example" }),
            json!({ "contact": " ", "contact_comm": "mako@acme-esa.example" }),
        ] {
            assert!(parse_ansprechpartner(&half).is_err(), "{half}");
        }
    }

    /// An explicit `msb_mp_id` short-circuits — no timeline resolution.
    #[test]
    fn explicit_msb_is_honoured() {
        let p = json!({ "malo_id": MALO, "msb_mp_id": "9903666000009" });
        assert_eq!(
            plan_werteanfrage_msb(&p, MALO).unwrap(),
            MsbResolution::Explicit("9903666000009".to_owned())
        );
    }

    /// Without `msb_mp_id`, an explicit `melo_id` + period resolves from the timeline.
    #[test]
    fn melo_and_period_resolve_from_timeline() {
        let p = json!({ "malo_id": MALO, "melo_id": MELO, "zeitraum_von": "2025-03-01", "zeitraum_bis": "2025-03-31" });
        assert_eq!(
            plan_werteanfrage_msb(&p, MALO).unwrap(),
            MsbResolution::FromTimeline {
                melo: MELO.to_owned(),
                von: date("2025-03-01"),
                bis: Some(date("2025-03-31")),
            }
        );
    }

    /// A Messlokation location doubles as the Messlokation when `melo_id` is omitted;
    /// `von` is the alias for `zeitraum_von`.
    #[test]
    fn melo_location_is_used_when_melo_id_absent() {
        let p = json!({ "lokations_id": MELO, "von": "2024-11-15" });
        assert_eq!(
            plan_werteanfrage_msb(&p, MELO).unwrap(),
            MsbResolution::FromTimeline {
                melo: MELO.to_owned(),
                von: date("2024-11-15"),
                bis: None,
            }
        );
    }

    /// A MaLo location with no `melo_id` cannot address the per-Messlokation timeline.
    #[test]
    fn malo_location_without_melo_id_is_rejected() {
        let p = json!({ "malo_id": MALO, "zeitraum_von": "2025-03-01" });
        assert!(matches!(
            plan_werteanfrage_msb(&p, MALO),
            Err(DispatchError::InvalidPayload(_))
        ));
    }

    /// A period end that is present and malformed is refused: reading it as
    /// absent would resolve the MSB for an open-ended period the caller never
    /// asked about.
    #[test]
    fn a_malformed_period_end_is_refused_not_dropped() {
        let p = json!({ "melo_id": MELO, "zeitraum_von": "2025-03-01", "zeitraum_bis": "bald" });
        assert!(matches!(
            plan_werteanfrage_msb(&p, MALO),
            Err(DispatchError::InvalidPayload(m)) if m.contains("zeitraum_bis")
        ));
    }

    /// Resolution needs a period start.
    #[test]
    fn missing_period_start_is_rejected() {
        let p = json!({ "melo_id": MELO });
        assert!(matches!(
            plan_werteanfrage_msb(&p, MALO),
            Err(DispatchError::InvalidPayload(_))
        ));
    }
}
