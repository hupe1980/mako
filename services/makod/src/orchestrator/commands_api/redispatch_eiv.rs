//! The Einsatzverantwortliche's doors — Redispatch 2.0 from the plant's side.
//!
//! Each sending door takes the document the EIV's own systems produced, parses
//! and validates it through `redispatch-xml`, holds its roles against the
//! Anwendungstabelle — sent by the EIV (`A27`) to the Data Provider (`A39`) —
//! and records the sending with the DP's acknowledgement window armed in the
//! same write. The body is `{ "dokument": "<xml>" }`; the answer names the
//! process.
//!
//! The release door answers an activation. It is the only way an activation
//! is answered, and it refuses a caller that is not a person: the command's
//! actor is stamped on the event, and an [`Akteur::System`] actor is refused
//! before anything is written.

use super::*;

use mako_redispatch::eiv;
use mako_redispatch::eiv::abruf::RUECKMELDUNG_ACK_WINDOW_LABEL as EIV_RUECKMELDUNG_ACK_WINDOW;

/// The validated document a door was given, with the facts the workflow
/// records.
struct EivDokument {
    sendung: eiv::Sendung,
    ack_key: String,
}

/// Parse and validate `payload["dokument"]` as a document of `erwartet`,
/// sent by the EIV to the Data Provider.
fn eiv_dokument(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    erwartet: redispatch_xml::DocumentType,
    felder: &[&str],
) -> Result<(redispatch_xml::Document, EivDokument), DispatchError> {
    let xml = payload
        .get("dokument")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| DispatchError::InvalidPayload("dokument (XML) is required".to_owned()))?;
    if let Some(feld) = payload
        .as_object()
        .and_then(|o| o.keys().find(|k| !felder.contains(&k.as_str())))
    {
        return Err(DispatchError::InvalidPayload(format!(
            "unknown field {feld:?}"
        )));
    }
    let doc = redispatch_xml::parse_and_validate(xml.as_bytes())
        .map_err(|e| DispatchError::InvalidPayload(format!("dokument: {e}")))?;
    if doc.document_type() != erwartet {
        return Err(DispatchError::InvalidPayload(format!(
            "dokument is a {:?}, this command sends a {erwartet:?}",
            doc.document_type()
        )));
    }
    if doc.sender_id() != state.own_mp_id(&["EIV"], "")? {
        return Err(DispatchError::InvalidPayload(
            "SenderIdentification must name the configured EIV".into(),
        ));
    }
    if doc.sender_role() != eiv::rollen::EIV {
        return Err(DispatchError::InvalidPayload(format!(
            "dokument names SenderRole {}, the EIV sends as {}",
            doc.sender_role(),
            eiv::rollen::EIV
        )));
    }
    if doc.receiver_role() != eiv::rollen::DATA_PROVIDER {
        return Err(DispatchError::InvalidPayload(format!(
            "dokument names ReceiverRole {}, the EIV sends to the Data Provider ({})",
            doc.receiver_role(),
            eiv::rollen::DATA_PROVIDER
        )));
    }
    let sendung = eiv::Sendung {
        digest: crate::redispatch_xml_ingest::document_digest(&doc)?,
        mrid: doc.mrid().to_owned(),
        dokumenttyp: doc.type_code().unwrap_or_default().to_owned(),
        sender: doc.sender_id().to_owned(),
        empfaenger: doc.receiver_id().to_owned(),
        gesendet_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
        ressourcen: sr_stammdaten(&doc),
    };
    let ack_key = crate::redispatch_xml_ingest::eiv_sending_key(&doc).ok_or_else(|| {
        DispatchError::InvalidPayload("document has no EIV acknowledgement address".to_owned())
    })?;
    Ok((doc, EivDokument { sendung, ack_key }))
}

/// What a Stammdaten document says about each SR that decides how an
/// activation of it is handled ([`eiv::abruf_fall`]); empty for any other
/// document.
fn sr_stammdaten(doc: &redispatch_xml::Document) -> Vec<eiv::SrStammdatum> {
    use redispatch_xml::documents::stammdaten::StatusDuldungsfall;
    let redispatch_xml::Document::Stammdaten(d) = doc else {
        return Vec::new();
    };
    let gueltig_ab = d
        .gueltig_ab
        .inner()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    d.sr_objekte
        .iter()
        .map(|sr| {
            let mut btr: Vec<String> = sr
                .enthaltene_tr
                .iter()
                .filter_map(|tr| tr.betreiber_tr.as_ref())
                .map(|b| b.code.as_str().to_owned())
                .collect();
            btr.sort();
            btr.dedup();
            eiv::SrStammdatum {
                sr_id: sr.code.clone(),
                duldungsfall: sr.status_duldungsfall.map(|s| s == StatusDuldungsfall::Yes),
                btr,
                gueltig_ab: gueltig_ab.clone(),
            }
        })
        .collect()
}

/// Record one sending under its own mRID, with the DP's acknowledgement window.
async fn sende<W>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    erwartet: redispatch_xml::DocumentType,
    workflow_name: &'static str,
    ack_label: &'static str,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow<Command = eiv::SendungCommand, State = eiv::SendungState>,
    Arc<mako_engine::store_slatedb::SlateDbStore>: mako_engine::event_store::AtomicAppend,
{
    let (_, dok) = eiv_dokument(state, payload, erwartet, &["dokument"])?;
    let locks = crate::ingest_dispatcher::business_key_locks();
    let _guard = locks.acquire(&dok.ack_key).await;
    match find_identity(state, &dok.ack_key, workflow_name).await {
        Ok(identity) => {
            let process_id = identity.process_id;
            let process = mako_engine::process::Process::<W, _>::from_identity(
                Arc::clone(&state.store),
                identity,
            );
            if process
                .state()
                .await?
                .sendung()
                .is_some_and(|s| s.digest == dok.sendung.digest)
            {
                return Ok(DispatchOutcome::Dispatched { process_id });
            }
            return Err(DispatchError::InvalidPayload(
                "the same Redispatch document revision has different content".into(),
            ));
        }
        Err(DispatchError::ProcessNotFound { .. }) => {}
        Err(error) => return Err(error),
    }
    let mrid = dok.sendung.mrid.clone();
    // A Stammdaten sending is found again by each SR it describes, when an
    // activation of that SR arrives.
    let sr_keys: Vec<String> = dok
        .sendung
        .ressourcen
        .iter()
        .map(|r| eiv::sr_stammdaten_key(&r.sr_id))
        .collect();
    let mut keys = vec![mrid.as_str(), dok.ack_key.as_str()];
    keys.extend(sr_keys.iter().map(String::as_str));
    let process_id = spawn_process::<W>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(workflow_name, latest_format_version()),
        eiv::SendungCommand::Senden(dok.sendung),
        &[(
            ack_label,
            time::OffsetDateTime::now_utc() + mako_redispatch::fristen::ACK_FRIST,
        )],
        &keys,
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

macro_rules! sende_door {
    ($cmd:ident, $dispatch:ident, $workflow:ty, $module:ident, $doctype:ident) => {
        pub(super) fn $cmd<'a>(
            s: &'a CommandsApiState,
            p: &'a serde_json::Value,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin($dispatch(s, p))
        }

        async fn $dispatch(
            state: &CommandsApiState,
            payload: &serde_json::Value,
        ) -> Result<DispatchOutcome, DispatchError> {
            sende::<$workflow>(
                state,
                payload,
                redispatch_xml::DocumentType::$doctype,
                eiv::$module::WORKFLOW_NAME,
                eiv::$module::ACK_WINDOW_LABEL,
            )
            .await
        }
    };
}

sende_door!(
    cmd_redispatch_eiv_planungsdaten_senden,
    dispatch_eiv_planungsdaten,
    eiv::PlanungsdatenSendungWorkflow,
    planungsdaten,
    PlannedResourceSchedule
);
sende_door!(
    cmd_redispatch_eiv_nichtbeanspruchbarkeit_senden,
    dispatch_eiv_nichtbeanspruchbarkeit,
    eiv::NichtbeanspruchbarkeitSendungWorkflow,
    nichtbeanspruchbarkeit,
    Unavailability
);
sende_door!(
    cmd_redispatch_eiv_stammdaten_senden,
    dispatch_eiv_stammdaten,
    eiv::StammdatenSendungWorkflow,
    stammdaten,
    Stammdaten
);
sende_door!(
    cmd_redispatch_eiv_kostenblatt_senden,
    dispatch_eiv_kostenblatt,
    eiv::KostenblattSendungWorkflow,
    kostenblatt,
    Kostenblatt
);

pub(super) fn cmd_redispatch_eiv_abruf_freigeben<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_eiv_abruf_freigeben(s, p))
}

/// The principal of a person's command; an unattended caller is refused.
fn freigebende_person() -> Result<String, DispatchError> {
    match befehls_akteur()? {
        Akteur::Person { principal } | Akteur::Freigabe { principal, .. } => Ok(principal),
        Akteur::System => Err(DispatchError::InvalidPayload(
            "an activation is answered only on a person's release — this command came \
             with no person as its actor"
                .to_owned(),
        )),
    }
}

/// Release the Rückmeldung zur Umsetzbarkeit for the activation
/// `payload["abruf_mrid"]`: `payload["dokument"]` is the `ActivationDocument`
/// `A41` the person reviewed.
async fn dispatch_eiv_abruf_freigeben(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let principal = freigebende_person()?;
    let abruf_mrid = payload
        .get("abruf_mrid")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| DispatchError::InvalidPayload("abruf_mrid is required".to_owned()))?
        .to_owned();
    let (doc, dok) = eiv_dokument(
        state,
        payload,
        redispatch_xml::DocumentType::Activation,
        &["dokument", "abruf_mrid"],
    )?;
    if doc.type_code() != Some(eiv::abruf::RUECKMELDUNG_DOKUMENTTYP) {
        return Err(DispatchError::InvalidPayload(format!(
            "dokument is DocumentType {:?}; the Rückmeldung zur Umsetzbarkeit is {}",
            doc.type_code().unwrap_or_default(),
            eiv::abruf::RUECKMELDUNG_DOKUMENTTYP
        )));
    }
    let redispatch_xml::Document::Activation(response) = &doc else {
        return Err(DispatchError::InvalidPayload(
            "expected an ActivationDocument".into(),
        ));
    };
    let Some((original, version)) = response
        .order_identification
        .as_ref()
        .zip(response.order_identification_version.as_ref())
    else {
        return Err(DispatchError::InvalidPayload(
            "OrderIdentification and OrderIdentificationVersion are required on the response"
                .into(),
        ));
    };
    if original.v.as_str() != abruf_mrid {
        return Err(DispatchError::InvalidPayload(
            "OrderIdentification differs from abruf_mrid".into(),
        ));
    }
    let key = eiv::abruf::order_key(
        doc.receiver_id(),
        doc.sender_id(),
        &abruf_mrid,
        version.v.get(),
    );
    let identity = find_identity(state, &key, eiv::abruf::WORKFLOW_NAME).await?;
    let process_id = identity.process_id;
    let process = mako_engine::process::Process::<
        eiv::AbrufWorkflow,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity.clone());
    let locks = crate::ingest_dispatcher::business_key_locks();
    let _guard = locks.acquire(&dok.ack_key).await;
    match find_identity(state, &dok.ack_key, eiv::abruf::WORKFLOW_NAME).await {
        Ok(existing) if existing.process_id != process_id => {
            return Err(DispatchError::InvalidPayload(
                "this response document already belongs to another activation".into(),
            ));
        }
        Ok(_) | Err(DispatchError::ProcessNotFound { .. }) => {}
        Err(error) => return Err(error),
    }
    let command = eiv::AbrufCommand::Freigeben(eiv::Freigabe {
        rueckmeldung_mrid: dok.sendung.mrid.clone(),
        digest: dok.sendung.digest.clone(),
        freigegeben_von: principal,
        freigegeben_at: dok.sendung.gesendet_at.clone(),
    });
    if probe::active() {
        return rehearse_resume::<eiv::AbrufWorkflow>(
            &process.state().await?,
            &identity.workflow_id.format_version,
            command,
        );
    }
    // The DP's acknowledgement of the Rückmeldung finds this process by the
    // Rückmeldung's mRID, so the key lands in the same write as the release.
    let keys = [mako_engine::event_store::CorrelationEntry {
        tenant_id: state.tenant_id,
        tag: dok.ack_key,
        process_id,
        identity: identity.clone(),
    }];
    let deadlines = [mako_engine::deadline::Deadline::new(
        process.stream_id().clone(),
        process_id,
        state.tenant_id,
        identity.workflow_id.clone(),
        EIV_RUECKMELDUNG_ACK_WINDOW,
        time::OffsetDateTime::now_utc() + mako_redispatch::fristen::ACK_FRIST,
    )];
    process
        .run(
            command,
            befehls_optionen()?
                .deadlines(&deadlines)
                .correlations(&keys)
                .snapshot(&state.snapshot_store, state.snapshot_interval),
        )
        .await?;
    Ok(DispatchOutcome::Dispatched { process_id })
}
