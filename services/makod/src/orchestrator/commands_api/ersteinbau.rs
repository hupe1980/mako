//! Ersteinbau eines iMS: gMSB announcements, wMSB decisions and LF/NB notices.
//! WiM Strom Teil 1, Kap. 3.5.2, pp. 61–64.

use mako_wim::ersteinbau::{ErsteinbauCommand, WimErsteinbauWorkflow};

use super::*;
use mako_service::market_reference::{Direction, MarketReference};

/// Body of `wim.ersteinbau.vorabinformation-senden`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VorabinformationBody {
    short_notice: Option<mako_wim::ersteinbau::ShortNotice>,
    /// The Messlokation the iMS is to be fitted at.
    melo_id: String,
    /// MP-ID of the wettbewerblicher MSB operating it.
    wmsb_mp_id: String,
    /// The planned Umstellungszeitpunkt, `YYYY-MM-DD` or `YYYYMMDD`.
    umstellungszeitpunkt: String,
}

/// Body of `wim.ersteinbau.beantworten`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AntwortBody {
    /// The Messlokation the Vorabinformation named.
    melo_id: String,
    /// Omit only when one eligible announcement is open for this party and location.
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<MarketReference>,
    /// The `E_0233` code — `A03` rides 21030, `A01`/`A02`/`A04` ride 21031.
    antwortcode: String,
}

/// Body of `wim.ersteinbau.scheitern-melden`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheiternBody {
    /// The Messlokation of the failed Eigenausbau.
    melo_id: String,
    /// Omit only when one eligible announcement is open for this party and location.
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<MarketReference>,
    /// `SG15 STS` DE 9013 — `Z74` kein Zugang or `Z75` Kommunikationsstörung.
    grund: String,
    /// Why, for the audit trail.
    #[serde(default)]
    reason: Option<String>,
}

fn parse_body<T: serde::de::DeserializeOwned>(
    payload: &serde_json::Value,
) -> Result<T, DispatchError> {
    mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))
}

fn melo(raw: &str) -> Result<MeLo, DispatchError> {
    extract_melo_id(&serde_json::json!({ "melo_id": raw }))
}

/// `YYYY-MM-DD` or `YYYYMMDD` in, the date out.
fn umstellungsdatum(raw: &str) -> Result<time::Date, DispatchError> {
    time::Date::parse(
        raw,
        time::macros::format_description!("[year]-[month]-[day]"),
    )
    .or_else(|_| time::Date::parse(raw, time::macros::format_description!("[year][month][day]")))
    .map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "\"umstellungszeitpunkt\" {raw:?} is not a date as YYYY-MM-DD or YYYYMMDD: {e}"
        ))
    })
}

pub(super) fn cmd_wim_ersteinbau_vorabinformation_senden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_ersteinbau_vorabinformation(
        s,
        p,
        time::OffsetDateTime::now_utc(),
    ))
}

pub(super) fn cmd_wim_ersteinbau_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_ersteinbau_antwort(s, p))
}

/// Check the planned sending day and open the gMSB's Vorgang for the wMSB answer.
pub(super) async fn dispatch_wim_ersteinbau_vorabinformation(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    now: time::OffsetDateTime,
) -> Result<DispatchOutcome, DispatchError> {
    let body: VorabinformationBody = parse_body(payload)?;
    let melo_id = melo(&body.melo_id)?;
    let wmsb = recipient(&body.wmsb_mp_id)?;
    let umstellung = umstellungsdatum(&body.umstellungszeitpunkt)?;

    let gmsb = super::answering_strom_msb(state)?;
    if wmsb.as_str() == gmsb {
        return Err(DispatchError::InvalidPayload(
            "the gMSB and wMSB need distinct MP-IDs".into(),
        ));
    }

    let sent_on = mako_fristen::berlin_date(now);
    if let Some(evidence) = &body.short_notice {
        evidence
            .validate(sent_on, umstellung)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    } else {
        let obligation = mako_fristen::vorlauf::vorlauf("wim.vorabinformation-ersteinbau-ims")
            .ok_or_else(|| {
                DispatchError::InvalidPayload(
                    "the Vorabinformation zum Ersteinbau has no Vorlauffrist in \
                 mako_fristen::vorlauf"
                        .to_owned(),
                )
            })?;
        match obligation.shape.check(
            mako_fristen::berlin_date(now),
            umstellung,
            mako_fristen::HolidayCalendar::BdewMaKo,
        ) {
            mako_fristen::vorlauf::VorlaufVerdict::Ok => {}
            mako_fristen::vorlauf::VorlaufVerdict::TooLate {
                earliest_possible, ..
            } => {
                return Err(DispatchError::InsufficientLeadTime {
                    field: "umstellungszeitpunkt",
                    earliest_possible,
                    source: obligation.source,
                });
            }
            _ => {
                return Err(DispatchError::InvalidPayload(
                    "the notice window cannot be calculated".into(),
                ));
            }
        }
    }
    let occupancy = find_occupying_process::<WimErsteinbauWorkflow>(
        state,
        melo_id.as_str(),
        mako_wim::ersteinbau::WORKFLOW_NAME,
    )
    .await?;
    if let Some(process_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id,
            malo_id: melo_id.as_str().to_owned(),
        });
    }

    let reference = uuid::Uuid::new_v4().simple().to_string();
    let sent = crate::orchestrator::market_reference::announcement(
        Direction::Outbound,
        gmsb,
        wmsb.as_str(),
        "MSB",
        &mako_wim::geraetewechsel::IftstaReferenz {
            dokumentennummer: reference.clone(),
            vorgangsnummer: "1".into(),
        },
    )
    .key(melo_id.as_str());
    let command = ErsteinbauCommand::SendVorabinformation {
        sent_on,
        short_notice: body.short_notice,
        gmsb: MarktpartnerCode::new(gmsb),
        wmsb,
        melo_id: melo_id.clone(),
        umstellungszeitpunkt: umstellung,
        message_ref: MessageRef::new(reference),
    };
    let process_id = spawn_process::<WimErsteinbauWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(mako_wim::ersteinbau::WORKFLOW_NAME, latest_format_version()),
        command,
        // The three-WT answer clock starts at receipt by the wMSB (WiM Teil 1, Kap. 3.5.2 Nr. 2, S. 62).
        &[],
        &[melo_id.as_str(), &sent],
    )
    .await?;
    drop(occupancy);
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_wim_ersteinbau_scheitern_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_ersteinbau_scheitern(s, p))
}

/// The wMSB reports the Scheitern of its Eigenausbau (WiM Teil 1 Kap. 3.5.2
/// Nr. 6) to every Marktrolle the process names (IFTSTA AHB 2.1 Kap. 6.4,
/// S. 24): the gMSB of the Vorgang, and the NB and the LF marktd names for
/// the Messlokation's one Marktlokation today. A party marktd cannot name is
/// escalated by the workflow, never skipped.
async fn dispatch_wim_ersteinbau_scheitern(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: ScheiternBody = parse_body(payload)?;
    let melo_id = melo(&body.melo_id)?;
    let own = super::answering_strom_msb(state)?;
    let key = crate::adapters::announcement_location(own, melo_id.as_str());
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&key)
        .await;
    let identity = select_announcement(
        state,
        &key,
        &melo_id,
        own,
        body.market_reference.as_ref(),
        Decision::OwnInstallation,
    )
    .await?;
    let grund = body.grund.trim().to_owned();
    if !mako_wim::ersteinbau::SCHEITERN_GRUENDE.contains(&grund.as_str()) {
        return Err(DispatchError::InvalidPayload(format!(
            "\"grund\" is one of {:?} (IFTSTA AHB 2.1 Kap. 6.4, S. 25–26), not {grund:?}",
            mako_wim::ersteinbau::SCHEITERN_GRUENDE
        )));
    }
    let reason = body.reason.unwrap_or_else(|| grund.clone());
    let (nb, lf) = nb_und_lf(state.marktd_client.as_deref(), melo_id.as_str()).await;
    dispatch_to_identity::<WimErsteinbauWorkflow, _>(state, identity, &[], move || {
        ErsteinbauCommand::MeldeScheitern {
            grund: grund.clone(),
            reason: reason.clone(),
            nb: nb.clone(),
            lf: lf.clone(),
        }
    })
    .await
}

/// The NB and the LF of the Messlokation's one Marktlokation today, as marktd
/// holds them; each `None` — and logged with why — when marktd cannot name it.
async fn nb_und_lf(
    marktd: Option<&mako_markt::marktd_client::MarktdClient>,
    melo_id: &str,
) -> (Option<MarktpartnerCode>, Option<MarktpartnerCode>) {
    let Some(marktd) = marktd else {
        return (None, None);
    };
    let day = mako_fristen::heute();
    match versorgung_der_messlokation(marktd, melo_id, day).await {
        Ok(v) => (
            (!v.nb_mp_id.is_empty()).then(|| MarktpartnerCode::new(v.nb_mp_id.as_str())),
            v.single_assignment_on(day)
                .map(|z| MarktpartnerCode::new(z.lf_mp_id.as_str())),
        ),
        Err(error) => {
            tracing::warn!(
                melo_id,
                ?error,
                "could not resolve the NB and LF of the Scheitermeldung"
            );
            (None, None)
        }
    }
}

async fn versorgung_der_messlokation(
    marktd: &mako_markt::marktd_client::MarktdClient,
    melo_id: &str,
    tag: time::Date,
) -> Result<mako_markt::repository::VersorgungsStatusRecord, DispatchError> {
    use mako_markt::domain::Lokationstyp;
    let edges = marktd
        .get_lokationen(melo_id, "melo", Some(&tag.to_string()))
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?;
    let malos: std::collections::BTreeSet<_> = edges
        .into_iter()
        .filter_map(|e| match (e.von_typ, e.nach_typ) {
            (Lokationstyp::Malo, Lokationstyp::Melo) if e.nach_id == melo_id => Some(e.von_id),
            (Lokationstyp::Melo, Lokationstyp::Malo) if e.von_id == melo_id => Some(e.nach_id),
            _ => None,
        })
        .collect();
    let mut linked = malos.iter();
    let malo = linked
        .next()
        .filter(|_| linked.next().is_none())
        .ok_or_else(|| {
            DispatchError::InvalidPayload("the notice requires one linked Marktlokation".into())
        })?;
    marktd
        .get_versorgung(malo)
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
        .filter(|v| v.malo_id.as_ref() == malo.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "missing supply record for the linked Marktlokation".into(),
            )
        })
}

/// Operator input for a regular new start after the wMSB's approval.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarktpartnerinformationBody {
    continuation: Option<mako_wim::ersteinbau::ContinuedAttempt>,
    melo_id: String,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<MarketReference>,
    preisreferenz: mako_engine::types::Preisreferenz,
}

pub(super) fn cmd_wim_ersteinbau_marktpartner_informieren<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_ersteinbau_information(
        state,
        payload,
        time::OffsetDateTime::now_utc(),
    ))
}

pub(super) async fn dispatch_wim_ersteinbau_information(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    now: time::OffsetDateTime,
) -> Result<DispatchOutcome, DispatchError> {
    let body: MarktpartnerinformationBody = parse_body(payload)?;
    let melo = melo(&body.melo_id)?;
    let own = super::answering_strom_msb(state)?;
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(melo.as_str())
        .await;
    if body.continuation.is_some() && body.market_reference.is_none() {
        return Err(DispatchError::InvalidPayload(
            "a continuation requires the original outgoing market_reference".into(),
        ));
    }
    let identity = select_announcement(
        state,
        melo.as_str(),
        &melo,
        own,
        body.market_reference.as_ref(),
        if body.continuation.is_some() {
            Decision::ContinueInstallation
        } else {
            Decision::InformPartners
        },
    )
    .await?;
    let versandtag = mako_fristen::berlin_date(now);
    let marktd = state
        .marktd_client
        .as_deref()
        .ok_or_else(|| DispatchError::MarktdUnavailable("no marktd client configured".into()))?;
    let supply = versorgung_der_messlokation(marktd, melo.as_str(), versandtag).await?;
    let information = marktpartnerinformation(&supply, body.preisreferenz, versandtag)?;
    let gmsb = MarktpartnerCode::new(own);
    dispatch_to_identity_in_version::<WimErsteinbauWorkflow, _>(
        state,
        identity,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let latest_send = match &body.continuation {
                Some(evidence) => current.continued_information_deadline(evidence, versandtag),
                None => current.information_deadline(),
            }
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            if versandtag > latest_send {
                return Err(DispatchError::NoticeWindowClosed { latest_send });
            }
            let nb = information.nb.clone();
            let cmd = ErsteinbauCommand::InformiereMarktpartner {
                continuation: body.continuation,
                gmsb,
                information,
                versandtag,
            };
            let output = WimErsteinbauWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            for notice in output
                .outbox
                .iter()
                .filter(|entry| entry.message_type.as_ref() == "IFTSTA")
            {
                let role = if notice.recipient.as_ref() == nb.as_str() {
                    "NB"
                } else {
                    "LF"
                };
                let findings = super::eog_stammdaten::edifact_findings_for_roles(
                    state,
                    notice,
                    fv,
                    versandtag,
                    &edi_energy::profile::PartnerContext::from_roles(
                        Some("MSB".into()),
                        Some(role.into()),
                    ),
                )
                .map_err(DispatchError::InvalidPayload)?;
                if !findings.is_empty() {
                    return Err(DispatchError::InvalidPayload(format!(
                        "IFTSTA 21029 for {role}: {}",
                        findings.join("; ")
                    )));
                }
            }
            Ok(cmd)
        },
    )
    .await
}

fn recipient(mp: &str) -> Result<MarktpartnerCode, DispatchError> {
    rubo4e::identifiers::MarktpartnerId::new(mp).map_err(|e| {
        DispatchError::InvalidPayload(format!("invalid notice recipient {mp:?}: {e}"))
    })?;
    if edi_energy::AgencyCode::for_mp_id(mp).is_none() {
        return Err(DispatchError::InvalidPayload(format!(
            "no NAD agency for {mp:?}"
        )));
    }
    Ok(MarktpartnerCode::new(mp))
}

fn marktpartnerinformation(
    supply: &mako_markt::repository::VersorgungsStatusRecord,
    preisreferenz: mako_engine::types::Preisreferenz,
    versandtag: time::Date,
) -> Result<mako_wim::ersteinbau::Marktpartnerinformation, DispatchError> {
    use mako_engine::types::Preisreferenz;
    let (Preisreferenz::Preisschluesselstamm(code) | Preisreferenz::ArtikelId(code)) =
        &preisreferenz;
    // RFF DE 1154 is an..70. Empty or padded input must not turn into a different reference.
    if code.trim().is_empty()
        || code.trim() != code
        || code.len() > 70
        || !code.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(DispatchError::InvalidPayload(
            "invalid LF price reference".into(),
        ));
    }
    // A pending Anmeldung is not a confirmed assignment. Neither an applicant
    // nor a former supplier is entitled to receive the LF's MaLo and price.
    let confirmed = || supply.bestaetigte_ab(versandtag);
    if confirmed().any(|z| {
        z.zuordnungsbeginn.is_none()
            || z.zuordnungsende
                .zip(z.zuordnungsbeginn)
                .is_some_and(|(end, start)| end < start)
    }) {
        return Err(DispatchError::InvalidPayload(
            "confirmed LF assignment has no valid effective period".into(),
        ));
    }
    if !confirmed().any(|z| z.zuordnungsbeginn.is_some_and(|start| start <= versandtag)) {
        return Err(DispatchError::InvalidPayload(
            "no current Lieferant for the linked Marktlokation".into(),
        ));
    }
    let lieferanten: std::collections::BTreeSet<_> = confirmed()
        .map(|z| recipient(&z.lf_mp_id))
        .collect::<Result<_, _>>()?;
    let nb = recipient(&supply.nb_mp_id)?;
    if lieferanten.contains(&nb) {
        return Err(DispatchError::InvalidPayload(
            "the NB and LF require separate MP-IDs".into(),
        ));
    }
    Ok(mako_wim::ersteinbau::Marktpartnerinformation {
        malo: mako_engine::types::MaLo::new(supply.malo_id.as_ref()),
        nb,
        lieferanten,
        preisreferenz,
    })
}

/// The wMSB answers an inbound 21029 with its `E_0233` code; the code's
/// cluster, not the caller, picks 21030 or 21031.
async fn dispatch_wim_ersteinbau_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: AntwortBody = parse_body(payload)?;
    let melo_id = melo(&body.melo_id)?;
    let own = super::answering_strom_msb(state)?;
    let key = crate::adapters::announcement_location(own, melo_id.as_str());
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&key)
        .await;
    let identity = select_announcement(
        state,
        &key,
        &melo_id,
        own,
        body.market_reference.as_ref(),
        Decision::Answer,
    )
    .await?;
    let antwort_code = body.antwortcode.trim().to_owned();
    dispatch_to_identity::<WimErsteinbauWorkflow, _>(state, identity, &[], move || {
        ErsteinbauCommand::DispatchAntwort { antwort_code }
    })
    .await
}

enum Decision {
    Answer,
    OwnInstallation,
    InformPartners,
    ContinueInstallation,
}

async fn select_announcement(
    state: &CommandsApiState,
    location: &str,
    melo: &MeLo,
    own: &str,
    requested: Option<&MarketReference>,
    decision: Decision,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    use mako_wim::ersteinbau::{ErsteinbauState, Seite, WORKFLOW_NAME};

    let identities = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, location)
        .await?;
    let mut candidates = Vec::new();
    for identity in identities
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == WORKFLOW_NAME)
    {
        let process = mako_engine::process::Process::<WimErsteinbauWorkflow, _>::from_identity(
            Arc::clone(&state.store),
            identity.clone(),
        );
        let current = process.state().await?;
        let (data, direction) = match (&decision, current.offen()) {
            (Decision::Answer, ErsteinbauState::Angekuendigt(data))
            | (Decision::OwnInstallation, ErsteinbauState::Eigenausbau(data))
                if data.seite == Seite::Wmsb && data.wmsb.as_str() == own =>
            {
                (data, Direction::Inbound)
            }
            (Decision::ContinueInstallation, _) => {
                let Some(data) = current
                    .notified_installation()
                    .filter(|d| d.gmsb.as_str() == own)
                else {
                    continue;
                };
                (data, Direction::Outbound)
            }
            (Decision::InformPartners, _) => {
                let Some(data) = current
                    .offen()
                    .pending_information()
                    .filter(|d| d.gmsb.as_str() == own)
                else {
                    continue;
                };
                (data, Direction::Outbound)
            }
            _ => continue,
        };
        if &data.melo_id != melo {
            continue;
        }
        let reference = crate::orchestrator::market_reference::announcement(
            direction,
            data.gmsb.as_str(),
            data.wmsb.as_str(),
            "MSB",
            &data.vorabinformation,
        );
        candidates.push((identity, reference));
    }
    super::select_market_reference(candidates, requested)
}
