//! GeLi Gas command wrappers and dispatchers.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;

pub(super) fn cmd_geli_lieferbeginn_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_lf_anmeldung(s, p, 44001))
}

pub(super) fn cmd_geli_lieferende_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_lf_anmeldung(s, p, 44004))
}

/// **44016** Kündigung beim Altlieferanten, LFN → LFA.
///
/// The Gas twin of `gpke.kuendigung.anmelden`. GeLi Gas 3.0 Kap. 3.1 makes the
/// electronic Kündigung the Neulieferant's own message to the Altlieferant —
/// the grid operator is not in it — and forbids the Altlieferant from refusing
/// it for want of a contractually agreed form.
pub(super) fn cmd_geli_kuendigung_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_lf_anmeldung(s, p, 44016))
}

pub(super) fn cmd_geli_lieferbeginn_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_antwort(s, p, true, 44_001))
}

pub(super) fn cmd_geli_lieferbeginn_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_antwort(s, p, false, 44_001))
}

pub(super) fn cmd_geli_lieferende_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_antwort(s, p, true, 44_004))
}

pub(super) fn cmd_geli_lieferende_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_antwort(s, p, false, 44_004))
}

pub(super) fn cmd_geli_gas_stornierung_initiieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_stornierung_initiieren(s, p))
}

pub(super) fn cmd_geli_gas_datenabruf_anfragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_datenabruf_anfragen(s, p))
}

pub(super) fn cmd_geli_eog_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_eog_anmelden(s, p))
}

/// Dispatch `geli.datenabruf.anfragen` — LF requests Gas quality data from NB.
///
/// Spawns a new [`GeliGasDatenabrufWorkflow`] and sends ORDERS 17103 outbound
/// to the GNB requesting Abrechnungsbrennwert and Zustandszahl. The GNB's
/// answer window is registered in the same write: ten Werktage after the
/// Anfrage, but not before the 10. Werktag of the month after the Zeitspanne
/// ends (GeLi Gas 3.0 Kap. 4.2).
///
/// ## Required payload fields
///
/// | Field     | Type   | Notes |
/// |-----------|--------|-------|
/// | `malo_id` | string | Gas Marktlokations-ID — resolves the GNB and keys the process |
/// | `melo_id` | string | Messlokations-ID the ORDERS `LOC+172` names (ORDERS AHB 1.1b Kap. 4.1.3) |
/// | `zeitspanne_von` | string | First Gastag of the requested Zeitspanne, `YYYY-MM-DD` |
/// | `zeitspanne_bis` | string | Last Gastag of the requested Zeitspanne, `YYYY-MM-DD` |
///
/// GeLi Gas 3.0 Kap. 4.2 (S. 13) admits only „die in der Vergangenheit
/// liegende Zeitspanne", asked „bis 12 Monate nach dem letzten Tag der
/// betreffenden Zeitspanne"; the ORDERS AHB's condition `[495]` holds both
/// `DTM+163` and `DTM+164` at or before the document date. A Zeitspanne whose
/// last Gastag has not ended, or ended more than twelve months ago, is refused.
pub(super) async fn dispatch_geli_gas_datenabruf_anfragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let melo = extract_melo_id(payload)?;
    // The Zeitspanne's end sets the earliest day the GNB may answer, so the
    // window cannot be computed without it — refused, not defaulted.
    let tag = |key: &str| {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "{key} (YYYY-MM-DD) is required — the Zeitspanne the Brennwert is asked \
                     for (GeLi Gas 3.0 Kap. 4.2)"
                ))
            })
            .and_then(|s| {
                time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]"))
                    .map_err(|e| DispatchError::InvalidPayload(format!("{key} {s:?}: {e}")))
            })
    };
    let zeitspanne_von = tag("zeitspanne_von")?;
    let zeitspanne_bis = tag("zeitspanne_bis")?;
    let gesendet_am = time::OffsetDateTime::now_utc();
    zeitspanne_in_der_vergangenheit(zeitspanne_von, zeitspanne_bis, gesendet_am)?;

    let malo_record = state
        .malo_cache
        .get(malo_id.as_str())
        .await
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string())))?
        .ok_or_else(|| DispatchError::MaloNotFound(malo_id.to_string()))?;

    let gnb_mp_id = malo_record
        .data_market_location
        .data_market_location_network_operators
        .iter()
        .max_by_key(|p| (p.execution_time_until.is_none(), &p.execution_time_from))
        .map(|p| MarktpartnerCode::new(format!("{:013}", p.market_partner_id)))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "MaLo {malo_id} has no network_operator — GNB MP-ID cannot be resolved",
            ))
        })?;

    let pid = Pruefidentifikator::new(17103).map_err(DispatchError::InvalidPayload)?;
    let message_ref = MessageRef::new(format!("DATENABRUF-{}", uuid::Uuid::new_v4()));
    let requester = state.own_mp_id(&["LFG"], "")?;
    let document_number = uuid::Uuid::new_v4().simple().to_string();
    let key = mako_service::market_reference::document_key(
        pid.as_u32(),
        &requester,
        gnb_mp_id.as_str(),
        &document_number,
    );
    let domain_cmd = GeliGasDatenabrufCommand::InitiateAnfrage {
        pid,
        sender: MarktpartnerCode::new(requester),
        receiver: gnb_mp_id,
        message_ref,
        document_number,
        messlokation: melo,
        zeitspanne_von,
        zeitspanne_bis,
    };

    let workflow_id = WorkflowId::new(GELI_GAS_DATENABRUF_WORKFLOW_NAME, latest_format_version());

    let due_at = mako_fristen::antwort::brennwert_zustandszahl_due(
        gesendet_am,
        zeitspanne_bis,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let process_id = spawn_process::<GeliGasDatenabrufWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(mako_geli_gas::datenabruf::ANTWORT_WINDOW_LABEL, due_at)],
        &[&key, malo_id.as_str()],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Refuse a Datenabruf Zeitspanne the GNB may not be asked for.
///
/// GeLi Gas 3.0 Kap. 4.2 (S. 13): the LF names „die in der Vergangenheit
/// liegende Zeitspanne", and „die Anfrage kann bis 12 Monate nach dem letzten
/// Tag der betreffenden Zeitspanne erfolgen". The Zeitspanne ends when the
/// Gastag after its last one begins — the `DTM+164` instant, which the ORDERS
/// AHB's `[495]` holds at or before the document date.
pub(super) fn zeitspanne_in_der_vergangenheit(
    von: time::Date,
    bis: time::Date,
    gesendet_am: time::OffsetDateTime,
) -> Result<(), DispatchError> {
    if von > bis {
        return Err(DispatchError::InvalidPayload(format!(
            "zeitspanne_von {von} lies after zeitspanne_bis {bis}"
        )));
    }
    let ende = bis
        .next_day()
        .map(|d| mako_fristen::tagesbeginn_utc(d, mako_fristen::Sparte::Gas))
        .ok_or_else(|| DispatchError::InvalidPayload(format!("zeitspanne_bis {bis}")))?;
    if ende > gesendet_am {
        return Err(DispatchError::InvalidPayload(format!(
            "zeitspanne_bis {bis}: the Zeitspanne must lie in the past — its last Gastag ends \
             at {ende}, after the Anfrage (GeLi Gas 3.0 Kap. 4.2, ORDERS AHB [495])"
        )));
    }
    // Twelve months after the last day, compared as calendar dates so that a
    // 29 February is answered by the last day of the following February.
    let heute = mako_fristen::berlin_date(gesendet_am);
    let tag = |d: time::Date, plus: i32| (d.year() + plus, u8::from(d.month()), d.day());
    if tag(heute, 0) > tag(bis, 1) {
        return Err(DispatchError::InvalidPayload(format!(
            "zeitspanne_bis {bis}: an Anfrage can be made up to 12 Monate after the last day of \
             the Zeitspanne (GeLi Gas 3.0 Kap. 4.2)"
        )));
    }
    Ok(())
}

/// Dispatch `geli.eog.anmelden` — GNB registers a Gas MaLo into Ersatz-/
/// Grundversorgung by sending UTILMD G **44013** (EoG Anmeldung) to the E/G
/// Lieferant. This is the Gas twin of `gpke.eog.anmelden` (Strom 55013).
///
/// Spawns a [`GeliGasSupplierChangeWorkflow`] in its GNB-initiator role
/// ([`GasSupplierChangeCommand::InitiateGnbProcess`]) and registers the E/G's
/// answer window atomically — „spätestens bis zum Ablauf des 2. Werktages"
/// (GeLi Gas 3.0 Kap. 3.3), out of `mako_fristen::antwort`. The window matters
/// beyond alerting: „Meldet sich der Ersatz-/ Grundversorger nicht
/// fristgerecht, ordnet der Netzbetreiber die Marktlokation zu dem von ihm
/// gemeldeten Termin dem Ersatz-/ Grundversorger zu", so its lapse completes
/// the Zuordnung.
///
/// The process is keyed by [`mako_geli_gas::gnb_anfrage_key`], not the bare
/// Marktlokation: on a deployment that is GNB and LF at once the 44013 returns
/// through the loopback and opens the LF's own process on that Marktlokation,
/// under the same workflow name.
///
/// The 44013 carries the Marktlokation's Stammdaten whole (UTILMD AHB Gas 1.2
/// Kap. 5.9; GeLi Gas 3.0 Kap. 3.3.2). They are read from marktd for the
/// Zuordnungsbeginn ([`super::eog_stammdaten`]) — the caller sends none, and a
/// fact marktd does not hold refuses the command naming it, as does a marktd
/// that does not answer. Before the spawn the 44013 is rendered and checked
/// against its AHB profile — the check the pre-send gate runs — so a command
/// whose message lacks a Muss part is refused here, naming it, rather than
/// written as a message the gate dead-letters.
///
/// ## Payload — [`mako_markt::commands::GeliEogAnmelden`]
///
/// | Field          | Type   | Notes |
/// |----------------|--------|-------|
/// | `malo_id`      | string | Gas Marktlokations-ID |
/// | `gv_mp_id`     | string | MP-ID of the E/G Lieferant (message receiver) |
/// | `process_date` | string | Zuordnungsbeginn `SG4 DTM+92`, ISO-8601 or `YYYYMMDD` |
/// | `bilanzierungsbeginn` | string | `SG4 DTM+158`, ISO-8601 or `YYYYMMDD` |
/// | `transaktionsgrund` | string | `SG4 STS+7` DE 9013 (`E06`/`Z02`/`Z36`/`Z37`/`Z39`/`ZC6`/`ZC7`/`ZT6`/`ZT7`/`ZZD`) |
///
/// Any other key is refused.
pub(super) async fn dispatch_geli_eog_anmelden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    const EOG_GAS_PID: u32 = 44013;

    let body: mako_markt::commands::GeliEogAnmelden =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "geli.eog.anmelden payload: {e} — Muss on the Anmeldung EoG 44013 \
                 (UTILMD AHB Gas 1.2 Kap. 5.9)"
            ))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let nonempty = |v: &str, field: &str| {
        let v = v.trim();
        if v.is_empty() {
            Err(DispatchError::InvalidPayload(format!(
                "\"{field}\" must not be empty — Muss on the Anmeldung EoG 44013 \
                 (UTILMD AHB Gas 1.2 Kap. 5.9)"
            )))
        } else {
            Ok(v.to_owned())
        }
    };
    let transaktionsgrund = nonempty(&body.transaktionsgrund, "transaktionsgrund")?;
    let bilanzierungsbeginn = nonempty(&body.bilanzierungsbeginn, "bilanzierungsbeginn")?;
    let gv_mp_id = nonempty(&body.gv_mp_id, "gv_mp_id")?;
    let process_date = body.process_date;
    let stichtag = super::eog_stammdaten::stichtag(&process_date)?;
    let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
    let stammdaten = super::eog_stammdaten::gas_44013(&record, &transaktionsgrund)?;

    let today = mako_fristen::heute();
    let document_date = format!(
        "{:04}{:02}{:02}",
        today.year(),
        u8::from(today.month()),
        today.day()
    );

    let pid = Pruefidentifikator::new(EOG_GAS_PID).map_err(DispatchError::InvalidPayload)?;
    let transaction = super::vorgangsnummer::neu("EOG");
    let gnb = state.own_mp_id(&["GNB"], "")?;
    let reply_key = crate::orchestrator::market_reference::gas_reply_key(
        EOG_GAS_PID,
        &gnb,
        &gv_mp_id,
        "E01",
        &transaction,
    );
    let domain_cmd = GasSupplierChangeCommand::InitiateGnbProcess {
        pid,
        sender: MarktpartnerCode::new(gnb),
        receiver: MarktpartnerCode::new(gv_mp_id),
        malo_id: malo_id.clone(),
        document_date,
        process_date,
        message_ref: MessageRef::new(transaction),
        transaktionsgrund: Some(transaktionsgrund),
        bilanzierungsbeginn: Some(bilanzierungsbeginn),
        stammdaten,
        decommissioning: None,
        abmeldungsanfrage: None,
    };
    {
        use mako_engine::workflow::Workflow as _;
        let out = GeliGasSupplierChangeWorkflow::handle(
            &mako_geli_gas::GasSupplierChangeState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    // Duplicate guard: refuse only while an Anfrage this GNB sent for the
    // Gas-MaLo is still running. An LF rejection is terminal and must not retire
    // the MaLo. See `find_occupying_process`.
    let gnb_key = mako_geli_gas::gnb_anfrage_key(malo_id.as_str());
    let occupancy = find_occupying_process::<GeliGasSupplierChangeWorkflow>(
        state,
        &gnb_key,
        mako_geli_gas::WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id    = %malo_id,
            process_id = %dup_id,
            "geli.eog.anmelden refused: a supplier-change process is still running for this Gas-MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    let workflow_id = WorkflowId::new(mako_geli_gas::WORKFLOW_NAME, latest_format_version());

    let due_at =
        mako_fristen::antwort::antwort_deadline(EOG_GAS_PID, time::OffsetDateTime::now_utc())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "PID {EOG_GAS_PID} has no published answer window in mako_fristen::antwort"
                ))
            })?;
    let process_id = spawn_process::<GeliGasSupplierChangeWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(mako_geli_gas::LIEFERBEGINN_RESPONSE_WINDOW_LABEL, due_at)],
        &[&gnb_key, &reply_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_geli_beendigung_zuordnung_anfragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_beendigung_zuordnung_anfragen(s, p))
}

/// Dispatch `geli.beendigung-zuordnung.anfragen` — the GNB's Abmeldungsanfrage
/// UTILMD G **44010** to the Altlieferant.
///
/// „Sofern die Marktlokation zum Anmeldedatum noch einem anderen Lieferanten
/// (Altlieferanten) zugeordnet ist, … stellt der Netzbetreiber unverzüglich eine
/// Abmeldungsanfrage an den Altlieferanten, die dieser dem Netzbetreiber
/// beantwortet" (GeLi Gas 3.0 Kap. 3.2.3, S. 9) — SD Lieferbeginn Nr. 3,
/// „Zeitgleich zu Prozessschritt 2" (AWH GeLi Gas V1.2 Kap. 2.5.2, S. 41).
/// Issued by `processd` when `E_3006` finds the Marktlokation assigned; the
/// Strom twin is `gpke.beendigung-zuordnung.anfragen`.
///
/// The spawned [`GeliGasSupplierChangeWorkflow`] (keyed by
/// [`mako_geli_gas::gnb_anfrage_key`], under which the LFA's 44011/44012
/// resume it) carries two windows from the start:
///
/// - the LFA's answer — „spätestens bis zum Ablauf des 3. WT nach Eingang der
///   Abmeldeanfrage des NB" (Nr. 4, S. 41), out of `mako_fristen::antwort`.
///   Its lapse releases the Marktlokation (GeLi Gas 3.0 Kap. 3.2.3) and
///   resumes the Anmeldung like an answer;
/// - the Information 44036 to the LFN, Ablauf des 4. WT nach Eingang der
///   Anmeldung (Nr. 2, S. 40), out of `mako_fristen::meldung`, which
///   `geli.zuordnung.informieren` discharges.
///
/// The Beendigung 44037 runs from the Bestätigung of the Anmeldung (Nr. 6) and
/// is registered when that 44002 goes out. Before the spawn the 44010 is
/// rendered and held against its AHB profile — the pre-send gate's check — so
/// a Muss part it lacks refuses the command by name.
///
/// ## Payload — [`mako_markt::commands::GeliBeendigungZuordnungAnfragen`]
///
/// Any other key is refused.
async fn dispatch_geli_beendigung_zuordnung_anfragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::lieferbeginn;

    let body: mako_markt::commands::GeliBeendigungZuordnungAnfragen =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "geli.beendigung-zuordnung.anfragen payload: {e} — the Abmeldungsanfrage 44010 \
                 (UTILMD AHB Gas 1.2 Kap. 5.7)"
            ))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let eingang = time::OffsetDateTime::parse(
        &body.anmeldung_eingang,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "\"anmeldung_eingang\" is not an RFC 3339 instant: {e}"
        ))
    })?;
    let anmeldedatum = super::eog_stammdaten::stichtag(&body.process_date)?;
    super::inquiry_origin(
        state,
        super::InquiryOrigin {
            process_id: &body.anmeldung_process_id,
            location: malo_id.as_str(),
            new_supplier: &body.lfn_mp_id,
            transaction: &body.anmeldung_vorgangsnummer,
            requested_start: anmeldedatum,
            received_at: eingang,
        },
        true,
    )
    .await?;
    let process_date = anmeldedatum
        .format(time::macros::format_description!("[year][month][day]"))
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let today = mako_fristen::heute();
    let document_date = format!(
        "{:04}{:02}{:02}",
        today.year(),
        u8::from(today.month()),
        today.day()
    );

    let pid = Pruefidentifikator::new(lieferbeginn::ABMELDUNGSANFRAGE_PID)
        .map_err(DispatchError::InvalidPayload)?;
    let vorgang = super::vorgangsnummer::neu("ANF");
    let antwort_key = lieferbeginn::abmeldungsantwort_key(
        malo_id.as_str(),
        &state.own_mp_id(&["GNB"], "")?,
        body.lfa_mp_id.trim(),
        &vorgang,
    );
    let domain_cmd = GasSupplierChangeCommand::InitiateGnbProcess {
        pid,
        sender: MarktpartnerCode::new(state.own_mp_id(&["GNB"], "")?),
        receiver: MarktpartnerCode::new(body.lfa_mp_id.trim()),
        malo_id: malo_id.clone(),
        document_date,
        process_date,
        message_ref: MessageRef::new(format!("ABMANF-GAS-{}", uuid::Uuid::new_v4())),
        transaktionsgrund: Some(
            lieferbeginn::abmeldungsanfrage_transaktionsgrund(body.transaktionsgrund.trim())
                .to_owned(),
        ),
        bilanzierungsbeginn: None,
        stammdaten: mako_engine::payload::Stammdaten::default(),
        decommissioning: None,
        abmeldungsanfrage: Some(Box::new(mako_geli_gas::GnbAbmeldungsanfrage {
            anmeldung_process_id: body.anmeldung_process_id.trim().to_owned(),
            anmeldung_vorgangsnummer: body.anmeldung_vorgangsnummer,
            lfn_mp_id: body.lfn_mp_id.trim().to_owned(),
            kunde_name: body.kunde_name,
            kunde_namensformat: body.kunde_namensformat,
            // `SG4 IDE+24` must be unique per outbound Vorgang.
            vorgangsnummer: vorgang,
        })),
    };
    {
        let out = GeliGasSupplierChangeWorkflow::handle(
            &mako_geli_gas::GasSupplierChangeState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    // Duplicate guard: one running Anfrage per Gas-MaLo and GNB-side key.
    let notice_key = anmeldung_meldepflicht_key(body.anmeldung_process_id.trim())?;
    let gnb_key = mako_geli_gas::gnb_anfrage_key(malo_id.as_str());
    let occupancy = find_occupying_process::<GeliGasSupplierChangeWorkflow>(
        state,
        &gnb_key,
        mako_geli_gas::WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id    = %malo_id,
            process_id = %dup_id,
            "geli.beendigung-zuordnung.anfragen refused: an Anfrage of this GNB is still running for this Gas-MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    let anfrage_pid = lieferbeginn::ABMELDUNGSANFRAGE_PID;
    let mut deadlines: Vec<(&'static str, time::OffsetDateTime)> =
        mako_fristen::antwort::antwort_deadline(anfrage_pid, time::OffsetDateTime::now_utc())
            .map(|due_at| (mako_geli_gas::LIEFERBEGINN_RESPONSE_WINDOW_LABEL, due_at))
            .into_iter()
            .collect();
    let information = mako_fristen::meldung::meldepflicht(44_001, 44_036)
        .ok_or_else(|| DispatchError::InvalidPayload("missing Gas information deadline".into()))?;
    deadlines.push((
        lieferbeginn::MELDEPFLICHT_INFORMATION_LABEL,
        information.due_at(
            eingang,
            anmeldedatum,
            mako_fristen::HolidayCalendar::BdewMaKo,
        ),
    ));

    let workflow_id = WorkflowId::new(mako_geli_gas::WORKFLOW_NAME, latest_format_version());
    let process_id = spawn_process::<GeliGasSupplierChangeWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &deadlines,
        &[&gnb_key, &notice_key, &antwort_key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Resolve the released 44010 by the exact application it serves.
async fn linked_inquiry(
    state: &CommandsApiState,
    parent_id: ProcessId,
) -> Result<Option<mako_geli_gas::GasSupplierChangeData>, DispatchError> {
    let key = anmeldung_meldepflicht_key(&parent_id.to_string())?;
    let inquiry = match find_identity(state, &key, mako_geli_gas::WORKFLOW_NAME).await {
        Ok(identity) => identity,
        Err(DispatchError::ProcessNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let process = mako_engine::process::Process::<GeliGasSupplierChangeWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        inquiry,
    );
    let current = process.state().await?;
    let mako_geli_gas::GasSupplierChangeState::Completed(data) = current.offen() else {
        return Err(DispatchError::InvalidPayload(
            "the incumbent has not released this Gas assignment".into(),
        ));
    };
    Ok(Some(data.clone()))
}

/// AWH GeLi Gas 1.2 chapter 2.5.2, pp. 41–45 binds step 6 to this release and step 5.
fn confirmed_end(
    parent: &mako_geli_gas::GasSupplierChangeData,
    inquiry: &mako_geli_gas::GasSupplierChangeData,
    parent_id: ProcessId,
    proposed: Option<time::Date>,
    confirmed_at: time::OffsetDateTime,
) -> Result<mako_geli_gas::lieferbeginn::BestaetigteBeendigung, DispatchError> {
    use super::eog_stammdaten::stichtag;
    let release = inquiry
        .abmeldungsanfrage
        .as_ref()
        .ok_or_else(|| DispatchError::InvalidPayload("expected a Gas Abmeldungsanfrage".into()))?;
    let requested = stichtag(&parent.process_date)?;
    if parent.pruefidentifikator.as_u32() != 44_001
        || inquiry.pruefidentifikator.as_u32() != 44_010
        || release.zustimmung != Some(true)
        || release.anmeldung_process_id != parent_id.to_string()
        || parent.vorgang.vorgangsnummer.as_deref() != Some(&release.anmeldung_vorgangsnummer)
        || parent.malo_id != inquiry.malo_id
        || parent.sender.as_str() != release.lfn_mp_id
        || parent.receiver != inquiry.sender
        || stichtag(&inquiry.process_date)? != requested
    {
        return Err(DispatchError::InvalidPayload(
            "the release does not match the confirmed Gas application".into(),
        ));
    }
    let ende = if let Some(reply) = &release.antwort {
        let boundary = reply.ende.as_deref().ok_or_else(|| {
            DispatchError::InvalidPayload("44011 requires its reported end".into())
        })?;
        mako_fristen::vorlauf::gas_lfa_zuordnungsende(
            requested,
            stichtag(boundary)?,
            reply.eingang,
            parent.vorgang.transaktionsgrund.as_deref(),
            mako_pruefung::Messtyp::from_bilanzierungsmethode(
                parent.bilanzierungsmethode.as_deref(),
            )
            .registrierende_messung(),
        )
        .ok_or_else(|| {
            DispatchError::InvalidPayload("the reported Gas end needs operator evidence".into())
        })?
    } else {
        requested
    };
    if proposed.is_some_and(|d| d != ende) {
        return Err(DispatchError::InvalidPayload(
            "lfa_lieferende differs from the effective end of the released Gas inquiry".into(),
        ));
    }
    let row = mako_fristen::meldung::meldepflicht(44_001, 44_037)
        .ok_or_else(|| DispatchError::InvalidPayload("missing 44037 dispatch window".into()))?;
    Ok(mako_geli_gas::lieferbeginn::BestaetigteBeendigung {
        lfa: inquiry.receiver.clone(),
        ende,
        faellig: row.due_at(
            confirmed_at,
            mako_fristen::berlin_date(confirmed_at),
            mako_fristen::HolidayCalendar::BdewMaKo,
        ),
    })
}

/// Cancel the LF's unanswered Gas request at its original recipient (GeLi Gas 3.0 ch. 2.7).
pub(super) async fn dispatch_geli_gas_stornierung_initiieren(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        malo_id: String,
    }
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let malo = extract_malo_id(&serde_json::json!({"malo_id": body.malo_id}))?;
    let no_original = || {
        DispatchError::InvalidPayload(format!(
            "no unanswered Gas request for {malo} (GeLi Gas 3.0 Kap. 2.7)"
        ))
    };
    let parent = match find_identity(
        state,
        malo.as_str(),
        mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
    )
    .await
    {
        Err(DispatchError::ProcessNotFound { .. }) => return Err(no_original()),
        other => other?,
    };
    let parent_id = parent.process_id;
    let original = mako_engine::process::Process::<GeliGasLfAnmeldungWorkflow, _>::from_identity(
        state.store.clone(),
        parent.clone(),
    )
    .state()
    .await?;
    let mako_geli_gas::GeliGasLfAnmeldungState::Pending(request) = original.offen() else {
        return Err(no_original());
    };
    let category =
        mako_geli_gas::lf_anmeldung::request_category(request.pruefidentifikator.as_u32())
            .ok_or_else(no_original)?;
    let receipts = crate::as4_evidence::As4Evidence::new((*state.store).clone(), state.tenant_id);
    if receipts
        .delivery_leg(parent_id, request.pruefidentifikator.as_u32())
        .await?
        .is_none_or(|leg| leg.recipient != request.receiver.as_str())
    {
        return Err(DispatchError::InvalidPayload(
            "the original Gas request has no confirmed delivery".into(),
        ));
    }
    let document = fresh_gas_document();
    let key = crate::orchestrator::market_reference::gas_reply_key(
        44_022,
        request.sender.as_str(),
        request.receiver.as_str(),
        category,
        &document.transaction,
    );
    let command = GeliGasLfAnmeldungCommand::RequestCancellation { document };
    let out = GeliGasLfAnmeldungWorkflow::handle(&original, command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &parent.workflow_id.format_version,
        &out.outbox,
    )?;
    dispatch_to_identity::<GeliGasLfAnmeldungWorkflow, _>(state, parent, &[&key], || command).await
}

fn fresh_gas_document() -> mako_geli_gas::lf_anmeldung::GasDocument {
    mako_geli_gas::lf_anmeldung::GasDocument {
        number: super::vorgangsnummer::neu("D"),
        transaction: super::vorgangsnummer::neu("T"),
    }
}

/// Dispatch a GeLi Gas LFN-side Anmeldung (44001), Abmeldung (44004) or
/// Kündigung beim Altlieferanten (44016).
///
/// Spawns a new [`GeliGasLfAnmeldungWorkflow`] and atomically registers the
/// **published** answer deadline for that PID from `mako_fristen::antwort` —
/// 4 Werktage for the Anmeldung, 3 for the Abmeldung and the Kündigung
/// (GeLi Gas 3.0 Kap. 3.1 / 3.2.3 / 3.2.2).
///
/// ## The Anmeldung NN 44001 — [`mako_markt::commands::GeliLieferbeginnAnmelden`]
///
/// The body is typed and refuses a key it does not declare. Besides the
/// Marktlokation, the Lieferbeginn, the Transaktionsgrund and the Bilanzkreis
/// it carries the Lieferant's contract facts the 44001 column makes Muss
/// (UTILMD AHB Gas 1.2 Kap. 5.6) — Abrechnungsintervall, Gruppenzuordnung,
/// Netznutzungsvertrag and Zahler, Gemeinderabatt, the Kunde with his
/// Korrespondenzanschrift and the Ablesekarte ([`super::lf_anmeldung_gas`]).
/// A missing or malformed one is refused naming it. Before the spawn the 44001
/// is rendered and checked against its profile — the check the pre-send gate
/// runs — so nothing is written that the gate would dead-letter.
///
/// ## The Abmeldung 44004 — [`mako_markt::commands::GeliLieferendeAnmelden`]
///
/// Sent to the grid operator. The Transaktionsgrund is Muss (`SG4 STS+7`,
/// `[2061]`); under `ZG9`/`ZH1`/`ZH2` the date is the Beginn the NB confirmed
/// and goes out as `DTM+92` (UTILMD AHB Gas 1.2 Kap. 5.5).
///
/// ## The Kündigung 44016 — [`mako_markt::commands::GeliKuendigungAnmelden`]
///
/// Sent to the Altlieferant named by `lfa_mp_id` (GeLi Gas 3.0 Kap. 3.1), never
/// to the grid operator.
///
/// Every Anfrage is rendered and held against its profile before the spawn; a
/// Transaktionsgrund the column does not admit is refused there.
pub(super) async fn dispatch_geli_lf_anmeldung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid_code: u32,
) -> Result<DispatchOutcome, DispatchError> {
    if !LF_ANMELDUNG_ANFRAGE_PIDS.contains(&pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "geli.lieferbeginn.anmelden: unsupported PID {pid_code}"
        )));
    }
    if pid_code == mako_geli_gas::lf_anmeldung::ANMELDUNG_PID_MIT_BILANZKREIS {
        let body: mako_markt::commands::GeliLieferbeginnAnmelden =
            mako_service::json_from_value(payload.clone()).map_err(|e| {
                DispatchError::InvalidPayload(format!(
                    "geli.lieferbeginn.anmelden payload: {e} — Muss on the Anmeldung NN 44001 \
                     (UTILMD AHB Gas 1.2 Kap. 5.6)"
                ))
            })?;
        let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
        let stammdaten = super::lf_anmeldung_gas::stammdaten_44001(&body).map_err(|fehlend| {
            DispatchError::InvalidPayload(format!(
                "geli.lieferbeginn.anmelden: the Anmeldung NN 44001 cannot carry: {}",
                fehlend.join("; ")
            ))
        })?;
        let receiver = gnb_of(state, &malo_id).await?;
        return spawn_geli_lf_anmeldung(
            state,
            LfAnfrage {
                pid_code,
                malo_id,
                receiver,
                process_date: body.process_date,
                transaktionsgrund: Some(body.transaktionsgrund),
                bilanzkreis: Some(body.bilanzkreis),
                stammdaten,
            },
        )
        .await;
    }

    if pid_code == mako_geli_gas::lf_anmeldung::ABMELDUNG_PID {
        let body: mako_markt::commands::GeliLieferendeAnmelden =
            mako_service::json_from_value(payload.clone()).map_err(|e| {
                DispatchError::InvalidPayload(format!(
                    "geli.lieferende.anmelden payload: {e} — `SG4 STS+7` is Muss on the \
                     Abmeldung NN 44004 (UTILMD AHB Gas 1.2 Kap. 5.5)"
                ))
            })?;
        let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
        let receiver = gnb_of(state, &malo_id).await?;
        return spawn_geli_lf_anmeldung(
            state,
            LfAnfrage {
                pid_code,
                malo_id,
                receiver,
                process_date: body.process_date,
                transaktionsgrund: Some(body.transaktionsgrund),
                bilanzkreis: None,
                stammdaten: mako_engine::payload::Stammdaten::default(),
            },
        )
        .await;
    }

    let body: mako_markt::commands::GeliKuendigungAnmelden =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "geli.kuendigung.anmelden payload: {e} — the Kündigung 44016 goes to the \
                 Altlieferant named by `lfa_mp_id` (GeLi Gas 3.0 Kap. 3.1)"
            ))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let lfa = rubo4e::identifiers::MarktpartnerId::new(body.lfa_mp_id.trim()).map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "geli.kuendigung.anmelden: lfa_mp_id {:?} is not an MP-ID: {e}",
            body.lfa_mp_id
        ))
    })?;
    spawn_geli_lf_anmeldung(
        state,
        LfAnfrage {
            pid_code,
            malo_id,
            receiver: MarktpartnerCode::new(lfa.to_string()),
            process_date: body.process_date,
            transaktionsgrund: None,
            bilanzkreis: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
        },
    )
    .await
}

/// The grid operator of `malo_id`, from the MaLo cache — the receiver of a
/// 44001 and a 44004.
async fn gnb_of(
    state: &CommandsApiState,
    malo_id: &MaLo,
) -> Result<MarktpartnerCode, DispatchError> {
    let malo_record = state
        .malo_cache
        .get(malo_id.as_str())
        .await
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string())))?
        .ok_or_else(|| DispatchError::MaloNotFound(malo_id.to_string()))?;
    malo_record
        .data_market_location
        .data_market_location_network_operators
        .iter()
        .max_by_key(|p| (p.execution_time_until.is_none(), &p.execution_time_from))
        .map(|p| MarktpartnerCode::new(format!("{:013}", p.market_partner_id)))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "MaLo {malo_id} has no network_operator — GNB MP-ID cannot be resolved",
            ))
        })
}

/// One LFN-side Anfrage as its door read it.
struct LfAnfrage {
    pid_code: u32,
    malo_id: MaLo,
    /// The GNB for a 44001/44004, the Altlieferant for a 44016.
    receiver: MarktpartnerCode,
    process_date: String,
    transaktionsgrund: Option<String>,
    bilanzkreis: Option<String>,
    stammdaten: mako_engine::payload::Stammdaten,
}

/// Spawn the LFN-side process for one Anfrage — the shared tail of
/// [`dispatch_geli_lf_anmeldung`].
async fn spawn_geli_lf_anmeldung(
    state: &CommandsApiState,
    anfrage: LfAnfrage,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::lf_anmeldung::WORKFLOW_NAME as GELI_LF_ANMELDUNG_WF;
    let LfAnfrage {
        pid_code,
        malo_id,
        receiver,
        process_date,
        transaktionsgrund,
        bilanzkreis,
        stammdaten,
    } = anfrage;

    let pid = Pruefidentifikator::new(pid_code).map_err(DispatchError::InvalidPayload)?;
    let document = fresh_gas_document();
    let sender = state.own_mp_id(&["LFG"], "")?;
    let category = mako_geli_gas::lf_anmeldung::request_category(pid_code)
        .ok_or_else(|| DispatchError::InvalidPayload("unknown Gas request category".into()))?;
    let key = crate::orchestrator::market_reference::gas_reply_key(
        pid_code,
        &sender,
        receiver.as_str(),
        category,
        &document.transaction,
    );
    let domain_cmd = GeliGasLfAnmeldungCommand::InitiateAnmeldung {
        document,
        pid,
        sender: MarktpartnerCode::new(sender),
        receiver,
        malo_id: malo_id.clone(),
        process_date,
        // SG4 STS Transaktionsgrund (DE 9013), rendered as the outbound STS.
        transaktionsgrund,
        // `SG10 CCI+Z19` DE 7037 — Muss on a 44001. GeLi Gas states the
        // Bilanzkreis in one segment; the Strom `SG8 SEQ+Z79` Produktpaket does
        // not exist here.
        bilanzkreis: bilanzkreis.filter(|s| !s.is_empty()),
        stammdaten,
        received_at: time::OffsetDateTime::now_utc(),
    };
    // Every Anfrage is rendered and held against its profile before anything
    // is written — the check the pre-send gate runs, which also says which
    // Transaktionsgründe the column admits.
    {
        use mako_engine::workflow::Workflow as _;
        let out = GeliGasLfAnmeldungWorkflow::handle(
            &mako_geli_gas::GeliGasLfAnmeldungState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    // Duplicate guard — a GNB rejection is terminal and must not retire the
    // Gas-MaLo. See `find_occupying_process`.
    let occupancy = find_occupying_process::<GeliGasLfAnmeldungWorkflow>(
        state,
        malo_id.as_str(),
        GELI_LF_ANMELDUNG_WF,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id = %malo_id,
            process_id = %dup_id,
            "geli.lieferbeginn.anmelden refused: active process already registered for this Gas-MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    let workflow_id = WorkflowId::new(GELI_LF_ANMELDUNG_WF, latest_format_version());
    // The counterparty's published answer window, from the one table four
    // services share. It is **not** 10 Werktage: that is the LFN's own
    // Vorlauffrist before Lieferbeginn, and sizing the answer queue by it
    // reports a lapsed Frist as still running for six Werktage.
    let deadlines: Vec<(&'static str, time::OffsetDateTime)> =
        mako_fristen::antwort::antwort_deadline(pid_code, time::OffsetDateTime::now_utc())
            .map(|due_at| (mako_geli_gas::LF_ANMELDUNG_RESPONSE_WINDOW_LABEL, due_at))
            .into_iter()
            .collect();
    let process_id = spawn_process::<GeliGasLfAnmeldungWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &deadlines,
        &[malo_id.as_str(), &key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Dispatch a GeLi Gas GNB→LFG Antwort to an existing
/// `GeliGasSupplierChangeWorkflow` process looked up by gas `malo_id`.
///
/// Called for `geli.lieferbeginn.bestaetigen`, `geli.lieferbeginn.ablehnen`,
/// `geli.lieferende.bestaetigen`, `geli.lieferende.ablehnen`.
pub(super) async fn dispatch_geli_gas_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
    request_pid: u32,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;

    let response_pid_code = mako_geli_gas::response_pid_for(request_pid, positive)
        .expect("registered answer pair")
        .as_u32();
    if payload
        .get("response_pid")
        .is_some_and(|v| v.as_u64() != Some(u64::from(response_pid_code)))
    {
        return Err(DispatchError::InvalidPayload(format!(
            "this command requires response_pid {response_pid_code}"
        )));
    }

    // `SG4 STS+E01` is Muss on every Antwortnachricht, and the Gas Codelisten
    // are a different alphabet from Strom's: `A16` where `E_0622` says `A02`,
    // `ZC5` where it says `A06`, `E17` where it says `A07`. The code is resolved
    // inside the tree the caller names — the Gas MIG does not carry DE 1131, so
    // `antwort_tree` is the key and nothing rides on the wire beside the code.
    let tree = payload
        .get("antwort_tree")
        .and_then(|v| v.as_str())
        .unwrap_or(default_gas_tree(response_pid_code));
    let antwort_code = payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "payload must contain \"antwort_code\" — the {tree} Antwortcode for \
                 SG4 STS+E01, which the AHB marks Muss on every Antwortnachricht"
            ))
        })?
        .to_owned();
    let entry = mako_pruefung::codes::lookup(tree, &antwort_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is not published by {tree}. Only codes from \
             that Codeliste are admissible."
        ))
    })?;
    // `None` means the code's tree is not on the agreement axis at all, which no
    // Gas Anmeldung/Abmeldung Codeliste is — refuse rather than guess.
    let Some(zustimmung) = entry.ist_zustimmung() else {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} belongs to {tree}, whose Cluster is \"{}\" — not \
             the Zustimmung/Ablehnung pair this command derives its answer PID from.",
            entry.cluster.label(),
        )));
    };
    antwort_rahmen(payload, tree, zustimmung)?;
    if zustimmung != positive {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is a{} in {tree}, but the command asks for a{}. \
             The published Cluster decides the answer PID.",
            if zustimmung {
                " Zustimmung"
            } else {
                "n Ablehnung"
            },
            if positive {
                " Bestätigung"
            } else {
                "n Ablehnung"
            },
        )));
    }

    let bemerkung = payload
        .get("bemerkung")
        .or_else(|| payload.get("reason"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    if entry.braucht_bemerkung && bemerkung.is_none() {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} requires a written Erläuterung in FTX+ACB — \
             pass \"bemerkung\""
        )));
    }

    let ablehnung = anmeldung_ablehnung(payload)?;
    ablehnung
        .pruefe(response_pid_code, &antwort_code)
        .map_err(DispatchError::InvalidPayload)?;

    // The tree the code was resolved in rides the event, so the Verlauf
    // reads its wording: a Lieferbeginn is answered from two.
    let antwort_ebd = tree.to_owned();
    let identity = decision_identity(
        state,
        malo_id.as_str(),
        mako_geli_gas::WORKFLOW_NAME,
        payload,
    )
    .await?;
    let parent_id = identity.process_id;
    let process = mako_engine::process::Process::<GeliGasSupplierChangeWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        identity.clone(),
    );
    let current = process.state().await?;
    let data = current
        .data()
        .filter(|d| d.pruefidentifikator.as_u32() == request_pid)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("this decision requires a {request_pid} process"))
        })?;
    let confirmation = response_pid_code == 44_002;
    let proposed = payload
        .get("lfa_lieferende")
        .map(|_| {
            require_payload_str(payload, "lfa_lieferende")
                .and_then(|d| super::eog_stammdaten::stichtag(&d))
        })
        .transpose()?;
    let mut stammdaten = mako_engine::payload::Stammdaten::default();
    let mut bilanzierungsbeginn = None;
    let mut future = Vec::new();
    if confirmation {
        if matches!(
            current.offen(),
            mako_geli_gas::GasSupplierChangeState::AntwortGesendet { .. }
                | mako_geli_gas::GasSupplierChangeState::Active(_)
        ) {
            use mako_engine::event_store::EventStore as _;
            let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &parent_id);
            let events = state.store.load(&stream).await?;
            let answer = events
                .iter()
                .rev()
                .find(|event| event.event_type.as_ref() == "GasSupplierChangeAntwortGesendet")
                .and_then(|event| {
                    serde_json::from_value::<mako_geli_gas::GasSupplierChangeEvent>(
                        event.payload.clone(),
                    )
                    .ok()
                });
            let matches = matches!(
                answer,
                Some(mako_geli_gas::GasSupplierChangeEvent::AntwortGesendet {
                    pid: 44_002,
                    accepted: true,
                    antwort_code: Some(code),
                    antwort_ebd: Some(tree),
                    reason,
                    ..
                }) if code == antwort_code && tree == antwort_ebd && reason == bemerkung
            );
            if matches
                && proposed.is_none_or(|d| {
                    data.beendigung
                        .as_ref()
                        .is_some_and(|committed| committed["process_date"] == d.to_string())
                })
            {
                return Ok(DispatchOutcome::Dispatched {
                    process_id: parent_id,
                });
            }
            return Err(DispatchError::InvalidPayload(
                "decision differs from the committed Gas confirmation".into(),
            ));
        }
        let original =
            data.vorgang.gas_anmeldung.as_deref().ok_or_else(|| {
                DispatchError::InvalidPayload("missing LF facts from 44001".into())
            })?;
        let start = super::eog_stammdaten::stichtag(&data.process_date)?;
        let exclusive_end = original
            .fixed_term
            .as_ref()
            .map(|t| super::eog_stammdaten::stichtag(&t.end))
            .transpose()?;
        if let Some(end) = exclusive_end {
            let last = end
                .previous_day()
                .filter(|day| *day >= start)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "the Gas supply term must end after it starts".into(),
                    )
                })?;
            let end_data = super::eog_stammdaten::lesen(state, malo_id.as_str(), last).await?;
            if end_data.malo_id != malo_id.as_str()
                || end_data.stichtag != last
                || end_data
                    .bilanzierung
                    .as_ref()
                    .and_then(|b| b.prognosegrundlage)
                    != Some(rubo4e::current::Prognosegrundlage::Werte)
            {
                return Err(DispatchError::InvalidPayload(
                    "the Gas balancing end requires hourly balancing on the final supplied day"
                        .into(),
                ));
            }
        }
        let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), start).await?;
        stammdaten = super::eog_stammdaten::gas_44002(
            &record,
            data.vorgang.transaktionsgrund.as_deref().unwrap_or(""),
            &original.stammdaten,
            &identity.workflow_id.format_version,
        )?;
        // Hourly balancing starts on the Netznutzungsbeginn (AWH GeLi Gas 1.2, chapter 5.2, p. 121).
        let supply = super::supply_record(state, malo_id.as_str(), data.receiver.as_str()).await?;
        future = super::collect_displacements(
            state,
            mako_engine::types::Sparte::Gas,
            &supply,
            data.receiver.as_str(),
            None,
            start,
            exclusive_end,
        )
        .await?;
        if future.iter().any(|d| d.tranche) {
            return Err(DispatchError::InvalidPayload(
                "a displaced Gas assignment must name the Marktlokation".into(),
            ));
        }
        bilanzierungsbeginn = Some(start);
    }
    let inquiry = if confirmation {
        linked_inquiry(state, parent_id).await?
    } else {
        None
    };
    dispatch_to_identity_in_version::<GeliGasSupplierChangeWorkflow, _>(
        state,
        identity,
        &[],
        move |current, fv| {
            let beendigung = match inquiry.as_ref() {
                Some(inquiry) => {
                    let parent = current.data().ok_or_else(|| {
                        DispatchError::InvalidPayload("missing Gas application".into())
                    })?;
                    Some(confirmed_end(
                        parent,
                        inquiry,
                        parent_id,
                        proposed,
                        time::OffsetDateTime::now_utc(),
                    )?)
                }
                None if proposed.is_some() => {
                    return Err(DispatchError::InvalidPayload(
                        "an earlier Gas end requires its released inquiry".into(),
                    ));
                }
                None => None,
            };
            let displacements = if future.is_empty() {
                None
            } else {
                let sent = time::OffsetDateTime::now_utc();
                let rule =
                    mako_fristen::meldung::meldepflicht(44_001, 44_038).ok_or_else(|| {
                        DispatchError::InvalidPayload("missing 44038 dispatch window".into())
                    })?;
                Some(mako_engine::lf_vorgang::DisplacedAssignments {
                    assignments: future,
                    due_at: rule.due_at(
                        sent,
                        mako_fristen::berlin_date(sent),
                        mako_fristen::HolidayCalendar::BdewMaKo,
                    ),
                })
            };
            let cmd = GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn,
                beendigung,
                accepted: positive,
                antwort_code,
                antwort_ebd: Some(antwort_ebd),
                bemerkung,
                obligations: vec![],
                displacements,
                stammdaten,
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung,
            };
            if confirmation {
                use mako_engine::workflow::Workflow as _;
                let out = GeliGasSupplierChangeWorkflow::handle(current, cmd.clone())
                    .map_err(|e| DispatchError::Engine(e.into()))?;
                super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            }
            Ok(cmd)
        },
    )
    .await
}

/// The facts an Ablehnung Anmeldung 44003 states beside its code, read off
/// the command payload.
///
/// | Field | Type | Beside | Segment |
/// |---|---|---|---|
/// | `lfa_antwortcode` | `G_0009` code | `Z35` | `SG4 STS+Z35` |
/// | `beteiligter` | MP-ID | `Z35` Altlieferant · `A04` nachfolgender NB | `SG12 NAD+VY` |
/// | `lieferbeginn_in_bearbeitung`, `naechste_bearbeitung` | `YYYY-MM-DD` | `ZC5` | `SG4 DTM+Z07` / `DTM+Z08` |
fn anmeldung_ablehnung(
    payload: &serde_json::Value,
) -> Result<mako_geli_gas::lieferbeginn::AnmeldungAblehnung, DispatchError> {
    let stated: serde_json::Map<_, _> = mako_geli_gas::lieferbeginn::AnmeldungAblehnung::KEYS
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), payload.get(*k)?.clone())))
        .collect();
    serde_json::from_value(stated.into()).map_err(|e| {
        DispatchError::InvalidPayload(format!("facts of an Ablehnung Anmeldung 44003: {e}"))
    })
}

/// The Gas Codeliste that governs an answer PID, when the caller does not name
/// one. An Anmeldung is answered out of `E_3005`/`E_3007`, an Abmeldung out of
/// `E_3019`.
const fn default_gas_tree(response_pid: u32) -> &'static str {
    match response_pid {
        44_005 | 44_006 => mako_pruefung::codes::EBD_ABMELDUNG_GAS_NB,
        _ => mako_pruefung::codes::EBD_LIEFERBEGINN_GAS,
    }
}

/// Settle or dispute a GeLi Gas AWH Sperrprozesse INVOIC (PID 31011).
///
/// Dispatched by `invoicd` after the plausibility check completes.
/// Business key = `invoice_ref` (EDIFACT message reference from the inbound INVOIC).
pub(super) async fn dispatch_geli_gas_invoic(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    settle: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let invoice_ref = extract_invoice_ref(payload)?;
    let reason = payload
        .get("ablehnungsgrund")
        .and_then(|v| v.as_str())
        .unwrap_or("Automatisch ermittelte Abweichung — GeLi Gas 31011")
        .to_owned();
    let message_ref = remadv_message_ref(payload);
    let antwort = remadv_antwort(payload);
    let identity = decision_identity(
        state,
        &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
        GELI_GAS_SPERRPROZESSE_INVOIC_WORKFLOW_NAME,
        payload,
    )
    .await?;
    dispatch_to_identity::<GeliGasSperrprozesseInvoicWorkflow, _>(state, identity, &[], move || {
        if settle {
            InvoicCommand::SettleInvoice {
                message_ref: message_ref.clone(),
            }
        } else {
            InvoicCommand::DisputeInvoice {
                message_ref: message_ref.clone(),
                reason: reason.clone(),
                antwort: antwort.clone(),
            }
        }
    })
    .await
}

/// Issue an outbound INVOIC 31011 (GNB/VNB issuer role).
///
/// `netzbilanzd` settles the AWH positions; this builds the INVOIC from the
/// payload's `rechnung` and spawns the process the payer's inbound REMADV
/// correlates back to ([`super::invoic_stellen`]). Mirrors
/// `wim.msb-rechnung.stellen`, which does the same for PID 31009.
async fn dispatch_geli_gas_awh_send_invoic(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let sender = payload
        .get("sender_mp_id")
        .or_else(|| payload.get("nb_mp_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let recipient = payload
        .get("recipient_mp_id")
        .or_else(|| payload.get("lf_mp_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    super::e_rechnung::edi_pruefen(state.marktd_client.as_deref(), payload, &recipient).await?;
    super::invoic_stellen::invoic_stellen::<GeliGasSperrprozesseInvoicWorkflow>(
        state,
        payload,
        super::invoic_stellen::Ausstellung {
            workflow_name: GELI_GAS_SPERRPROZESSE_INVOIC_WORKFLOW_NAME,
            pid: 31011,
            sender: &sender,
            recipient: &recipient,
        },
    )
    .await
}

pub(super) fn cmd_sonstige_leistung_rechnung_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_awh_send_invoic(s, p))
}

pub(super) fn cmd_sonstige_leistung_rechnung_annehmen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_invoic(s, p, true))
}

pub(super) fn cmd_sonstige_leistung_rechnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_gas_invoic(s, p, false))
}

// ── The answers the Gas supplier owes ─────────────────────────────────────────
//
// One dispatcher per process, both commands of a pair landing on it: whether
// the Bestätigungs- or the Ablehnungs-PID goes out is decided by the
// Antwortcode's published Cluster, not by the command name the ERP called.
// `Z01` „Zustimmung mit Terminänderung" reads like a refusal and is a
// Zustimmung; a name-driven split would send it as the wrong message.

/// Dispatch the supplier's answer to a **Abmeldung NN vom NB** (44008/44009).
pub(super) async fn dispatch_geli_abmeldung_nb_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    dispatch_geli_lf_antwort(
        state,
        payload,
        mako_pruefung::codes::EBD_ABMELDUNG_GAS,
        positive,
    )
    .await
}

pub(super) fn cmd_geli_abmeldung_nb_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_abmeldung_nb_antwort(s, p, true))
}

pub(super) fn cmd_geli_abmeldung_nb_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_abmeldung_nb_antwort(s, p, false))
}

/// Dispatch the supplier's answer to a **Abmeldungsanfrage des NB** (44011/44012).
pub(super) async fn dispatch_geli_abmeldungsanfrage_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    dispatch_geli_lf_antwort(
        state,
        payload,
        mako_pruefung::codes::EBD_ABMELDUNGSANFRAGE_GAS,
        positive,
    )
    .await
}

pub(super) fn cmd_geli_abmeldungsanfrage_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_abmeldungsanfrage_antwort(s, p, true))
}

pub(super) fn cmd_geli_abmeldungsanfrage_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_abmeldungsanfrage_antwort(s, p, false))
}

/// Dispatch the supplier's answer to a **Kündigung beim alten Lieferanten** (44017/44018).
/// A Bestätigung 44017 carries the LFA's Vorjahresverbrauch in
/// `vorjahresverbrauch_kwh` (`SG9 QTY+Z09`, whole kWh, Muss) beside the
/// Kunde des LF and the Marktlokationsanschrift marktd holds on the
/// Kündigung's date (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–35); the Ablehnung
/// 44018 carries none of them.
pub(super) async fn dispatch_geli_kuendigung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let ebd = mako_pruefung::codes::EBD_KUENDIGUNG_GAS;
    let (antwort_code, zustimmung) = geli_antwortcode(payload, ebd)?;
    antwort_rahmen(payload, ebd, zustimmung)?;
    befehl_passt(&antwort_code, ebd, zustimmung, positive)?;
    let vorjahresverbrauch = payload
        .get("vorjahresverbrauch_kwh")
        .map(|v| {
            v.as_u64().ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "\"vorjahresverbrauch_kwh\" {v} is not a whole number of kWh ≥ 0 — SG9 \
                     QTY+Z09, Bedingungen [902] and [937] (UTILMD AHB Gas 1.2 Kap. 5.3, S. 34)"
                ))
            })
        })
        .transpose()?;
    match (zustimmung, vorjahresverbrauch) {
        (true, None) => Err(DispatchError::InvalidPayload(
            "\"vorjahresverbrauch_kwh\" is required — the Bestätigung Kündigung 44017 makes SG8 \
             SEQ+Z01 with SG9 QTY+Z09 Vorjahresverbrauch Muss (UTILMD AHB Gas 1.2 Kap. 5.3, \
             S. 33–34)"
                .into(),
        )),
        (false, Some(_)) => Err(DispatchError::InvalidPayload(
            "\"vorjahresverbrauch_kwh\" rides the Bestätigung 44017 alone — the 44018 column \
             lists no SG8 (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33)"
                .into(),
        )),
        _ => {
            answer_gas_supplier_change(
                state,
                payload,
                zustimmung,
                &antwort_code,
                Some(ebd),
                vorjahresverbrauch,
            )
            .await
        }
    }
}

pub(super) fn cmd_geli_kuendigung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_kuendigung_antwort(s, p, true))
}

pub(super) fn cmd_geli_kuendigung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_kuendigung_antwort(s, p, false))
}

/// Dispatch the E/G supplier's answer to a Gas **EoG-Anmeldung** (44014/44015).
///
/// `E_3008`; the Gas twin of `gpke.eog.bestaetigen`. An Ablehnung 44015 is
/// the bare answer. A Bestätigung **44014** is read as
/// [`mako_markt::commands::GeliEogBestaetigen`], refusing a key it does not
/// declare. It carries the Marktlokation's record whole (UTILMD AHB Gas 1.2
/// Kap. 5.9) — read from marktd on the process's Zuordnungsbeginn, as the
/// 44013 was ([`super::eog_stammdaten`]) — and two facts of the LF's own the
/// command must state:
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `bilanzkreis` | string | `SG10 CCI+Z19` Bilanzkreis (Muss with `DTM+158`) |
/// | `abrechnungsintervall_monate` | `1`, `3`, `6` or `12` | `SG6 DTM+Z20` Abrechnungsintervall des LF — the four entries UTILMD MIG Gas G1.2 S. 55 admits |
///
/// A missing one is refused naming it, as is a fact marktd does not hold; the
/// rendered 44014 is checked against its profile before anything is written.
pub(super) async fn dispatch_geli_eog_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let ebd = mako_pruefung::codes::EBD_ANMELDUNG_EOG_GAS;
    let (antwort_code, zustimmung) = geli_antwortcode(payload, ebd)?;
    befehl_passt(&antwort_code, ebd, zustimmung, positive)?;
    if !zustimmung {
        return answer_gas_supplier_change(state, payload, false, &antwort_code, Some(ebd), None)
            .await;
    }
    let body: mako_markt::commands::GeliEogBestaetigen =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "geli.eog.bestaetigen payload: {e} (Bestätigung EoG 44014, UTILMD AHB Gas 1.2 \
                 Kap. 5.9)"
            ))
        })?;
    let refuse = |field: &str, what: &str| {
        DispatchError::InvalidPayload(format!(
            "\"{field}\" is required — {what}, Muss on the Bestätigung EoG 44014 \
             (UTILMD AHB Gas 1.2 Kap. 5.9)"
        ))
    };
    let bilanzkreis = body
        .bilanzkreis
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refuse("bilanzkreis", "the LF's Bilanzkreis (SG10 CCI+Z19)"))?
        .to_owned();
    let abrechnungsintervall_monate = body
        .abrechnungsintervall_monate
        .filter(|n| mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE.contains(n))
        .ok_or_else(|| {
            refuse(
                "abrechnungsintervall_monate",
                "the LF's Abrechnungsintervall in Monaten, 1, 3, 6 or 12 (SG6 DTM+Z20, \
                 DE 2379 802; UTILMD MIG Gas G1.2 S. 55)",
            )
        })?;
    let malo_id = extract_malo_id(payload)?;
    let bemerkung = body.bemerkung.or(body.reason);

    let current = super::current_state::<GeliGasSupplierChangeWorkflow>(
        state,
        malo_id.as_str(),
        mako_geli_gas::WORKFLOW_NAME,
    )
    .await?;
    let mako_geli_gas::GasSupplierChangeState::ValidationPassed(data) = &current else {
        return Err(DispatchError::InvalidPayload(format!(
            "the Gas process on {malo_id} owes no answer (state {})",
            current.status_str()
        )));
    };
    let transaktionsgrund = data.vorgang.transaktionsgrund.clone().unwrap_or_default();
    let stichtag = super::eog_stammdaten::stichtag(&data.process_date)?;
    let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
    let stammdaten = super::eog_stammdaten::gas_44014(
        &record,
        &transaktionsgrund,
        &super::eog_stammdaten::LfEogFakten {
            bilanzkreis: &bilanzkreis,
            abrechnungsintervall_monate,
        },
    )?;

    dispatch_to_process_in_version::<GeliGasSupplierChangeWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_geli_gas::WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let cmd = GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code,
                antwort_ebd: Some(ebd.to_owned()),
                bemerkung,
                obligations: vec![],
                displacements: None,
                stammdaten,
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
            };
            let out = GeliGasSupplierChangeWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// Resolve `antwort_code` against its Gas Codeliste: the code and whether its
/// Cluster is a Zustimmung.
fn geli_antwortcode(
    payload: &serde_json::Value,
    ebd: &str,
) -> Result<(String, bool), DispatchError> {
    let antwort_code = payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "payload must contain \"antwort_code\" — a code from the {ebd} Codeliste, \
                 rendered into SG4 STS+E01 of the answering UTILMD"
            ))
        })?;
    let entry = mako_pruefung::codes::lookup(ebd, antwort_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is not published by {ebd}"
        ))
    })?;
    let zustimmung = entry.ist_zustimmung().ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} belongs to {ebd}, whose Cluster is \"{}\" — not the \
             Zustimmung/Ablehnung pair this answer's PID is derived from.",
            entry.cluster.label(),
        ))
    })?;
    Ok((antwort_code.to_owned(), zustimmung))
}

/// The command names the answer it sends: `.bestaetigen` with an
/// Ablehnungscode, or `.ablehnen` with a Zustimmung, is refused rather than
/// sent as the answer the code implies.
pub(super) fn befehl_passt(
    antwort_code: &str,
    ebd: &str,
    zustimmung: bool,
    positive: bool,
) -> Result<(), DispatchError> {
    if zustimmung == positive {
        return Ok(());
    }
    Err(DispatchError::InvalidPayload(format!(
        "Antwortcode {antwort_code:?} is a{} in {ebd}, but the command asks for a{}. The \
         published Cluster decides the answer PID; the two may not disagree.",
        if zustimmung {
            " Zustimmung"
        } else {
            "n Ablehnung"
        },
        if positive {
            " Bestätigung"
        } else {
            "n Ablehnung"
        },
    )))
}

pub(super) fn cmd_geli_eog_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_eog_antwort(s, p, true))
}

pub(super) fn cmd_geli_eog_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_eog_antwort(s, p, false))
}

/// Shared body: resolve the Antwortcode against its Gas Codeliste, then answer.
async fn dispatch_geli_lf_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    ebd: &str,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let (antwort_code, zustimmung) = geli_antwortcode(payload, ebd)?;
    antwort_rahmen(payload, ebd, zustimmung)?;
    befehl_passt(&antwort_code, ebd, zustimmung, positive)?;
    answer_gas_supplier_change(state, payload, zustimmung, &antwort_code, Some(ebd), None).await
}

/// `ebd` is the tree the code was resolved in, which the event names so the
/// Verlauf reads its wording; `None` leaves it to the process's only tree.
async fn answer_gas_supplier_change(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
    antwort_code: &str,
    ebd: Option<&str>,
    vorjahresverbrauch_kwh: Option<u64>,
) -> Result<DispatchOutcome, DispatchError> {
    let antwort_code = antwort_code.to_owned();
    let antwort_ebd = ebd.map(str::to_owned);
    let malo_id = extract_malo_id(payload)?;
    let kuendigungsangaben = super::gpke::kuendigungsangaben(payload)?.unwrap_or_default();
    let reason = payload
        .get("bemerkung")
        .or_else(|| payload.get("reason"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    // The LFA's own date on a 44011 / 44017; the workflow refuses it on any
    // other answer.
    let termin = match payload.get("termin").and_then(|v| v.as_str()) {
        Some(t) if t.len() == 8 && t.bytes().all(|b| b.is_ascii_digit()) => Some(t.to_owned()),
        Some(t) => {
            return Err(DispatchError::InvalidPayload(format!(
                "\"termin\" {t:?} is not a date YYYYMMDD"
            )));
        }
        None => None,
    };

    let key = if ebd == Some(mako_pruefung::codes::EBD_ABMELDUNGSANFRAGE_GAS) {
        mako_geli_gas::lieferbeginn::lfa_anfrage_key(malo_id.as_str())
    } else {
        malo_id.as_str().to_owned()
    };
    let identity = decision_identity(state, &key, mako_geli_gas::WORKFLOW_NAME, payload).await?;
    let stammdaten = match vorjahresverbrauch_kwh {
        None => mako_engine::payload::Stammdaten::default(),
        Some(kwh) => {
            let current = mako_engine::process::Process::<
                GeliGasSupplierChangeWorkflow,
                std::sync::Arc<mako_engine::store_slatedb::SlateDbStore>,
            >::from_identity(
                std::sync::Arc::clone(&state.store), identity.clone()
            )
            .state()
            .await?;
            let mako_geli_gas::GasSupplierChangeState::ValidationPassed(data) = &current else {
                return Err(DispatchError::InvalidPayload(format!(
                    "the Gas process on {malo_id} owes no answer (state {})",
                    current.status_str()
                )));
            };
            let stichtag = super::eog_stammdaten::stichtag(&data.process_date)?;
            let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
            super::eog_stammdaten::gas_44017(&record, kwh)?
        }
    };
    dispatch_to_identity::<GeliGasSupplierChangeWorkflow, _>(state, identity, &[], move || {
        GasSupplierChangeCommand::SendAntwort {
            bilanzierungsbeginn: None,
            beendigung: None,
            accepted,
            antwort_code: antwort_code.clone(),
            antwort_ebd: antwort_ebd.clone(),
            bemerkung: reason.clone(),
            obligations: vec![],
            displacements: None,
            stammdaten: stammdaten.clone(),
            termin: termin.clone(),
            kuendigungsangaben: kuendigungsangaben.clone(),
            ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
        }
    })
    .await
}

// ── GeLi Gas Informationsmeldungen (44036 / 44037 / 44038) ────────────────────

pub(super) fn cmd_geli_zuordnung_informieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_zuordnungsmeldung(
        s,
        p,
        mako_geli_gas::zuordnungsmeldung::Zuordnungsmeldung::Information,
    ))
}

pub(super) fn cmd_geli_zuordnung_beenden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(replay_gas_beendigung(s, p))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GasBeendigungReplay {
    anmeldung_process_id: ProcessId,
    malo_id: MaloId,
    empfaenger_mp_id: MarktpartnerCode,
    transaktionsgrund: String,
    process_date: String,
}

async fn replay_gas_beendigung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: GasBeendigungReplay = serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("44037 replay: {e}")))?;
    let identity = find_correlated_identity(
        state,
        body.malo_id.as_ref(),
        mako_geli_gas::WORKFLOW_NAME,
        Some(body.anmeldung_process_id),
    )
    .await?;
    let notice = mako_geli_gas::zuordnungsmeldung::ZuordnungsmeldungCommand::Senden {
        meldung: mako_geli_gas::zuordnungsmeldung::Zuordnungsmeldung::Beendigung,
        sender: MarktpartnerCode::new(state.own_mp_id(&["GNB"], "")?),
        receiver: body.empfaenger_mp_id,
        location_id: MaLo::new(body.malo_id.as_ref()),
        transaktionsgrund: body.transaktionsgrund,
        process_date: Some(super::eog_stammdaten::stichtag(&body.process_date)?.to_string()),
        bilanzierungsende: None,
        beteiligte: vec![],
        referenz_vorgangsnummer: None,
    };
    dispatch_to_identity::<GeliGasSupplierChangeWorkflow, _>(state, identity, &[], || {
        GasSupplierChangeCommand::SendeMeldung(Box::new(notice))
    })
    .await
}

pub(super) fn cmd_geli_zuordnung_aufheben<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    if p.get("anmeldung_process_id").is_some() {
        return Box::pin(async move {
            use mako_engine::workflow::Workflow as _;
            let (malo, id) = super::displacement_origin(p)?;
            let identity =
                find_correlated_identity(s, malo.as_str(), mako_geli_gas::WORKFLOW_NAME, Some(id))
                    .await?;
            dispatch_to_identity_in_version::<GeliGasSupplierChangeWorkflow, _>(
                s,
                identity,
                &[],
                |current, fv| {
                    let cmd = GasSupplierChangeCommand::SendAufhebungen;
                    let output = GeliGasSupplierChangeWorkflow::handle(current, cmd.clone())
                        .map_err(|e| DispatchError::Engine(e.into()))?;
                    super::eog_stammdaten::refuse_what_the_gate_refuses(s, fv, &output.outbox)?;
                    Ok(cmd)
                },
            )
            .await
        });
    }
    Box::pin(dispatch_geli_zuordnungsmeldung(
        s,
        p,
        mako_geli_gas::zuordnungsmeldung::Zuordnungsmeldung::Aufhebung,
    ))
}

/// Dispatch one of the GNB's three Informationsmeldungen.
///
/// The Gas twin of `dispatch_gpke_zuordnungsmeldung`, with two payload
/// differences: there is no `tranche` flag — every Gas Vorgang names a
/// `SG5 LOC+172` Meldepunkt — and `bilanzierungsende` rides `SG4 DTM+159`,
/// Soll on 44037/44038 „wenn eine Bilanzierung stattfindet" (Bedingung `[29]`).
async fn dispatch_geli_zuordnungsmeldung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    meldung: mako_geli_gas::zuordnungsmeldung::Zuordnungsmeldung,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let receiver = require_payload_str(payload, "empfaenger_mp_id")?;
    let transaktionsgrund = require_payload_str(payload, "transaktionsgrund")?;

    if meldung == mako_geli_gas::zuordnungsmeldung::Zuordnungsmeldung::Aufhebung
        && transaktionsgrund == "ZH0"
    {
        return Err(DispatchError::InvalidPayload(
            "a Lieferbeginn 44038 (ZH0) requires its originating anmeldung_process_id".into(),
        ));
    }
    let domain_cmd = mako_geli_gas::zuordnungsmeldung::ZuordnungsmeldungCommand::Senden {
        meldung,
        sender: MarktpartnerCode::new(state.own_mp_id(&["GNB"], "")?),
        receiver: MarktpartnerCode::new(receiver),
        location_id: malo_id.clone(),
        transaktionsgrund,
        process_date: payload
            .get("process_date")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        bilanzierungsende: payload
            .get("bilanzierungsende")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        beteiligte: beteiligte_marktpartner(payload),
        referenz_vorgangsnummer: payload
            .get("referenz_vorgangsnummer")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    };

    if payload.get("anmeldung_process_id").is_some() {
        let key =
            anmeldung_meldepflicht_key(&require_payload_str(payload, "anmeldung_process_id")?)?;
        return dispatch_to_process_in_version::<GeliGasSupplierChangeWorkflow, _>(
            state,
            &key,
            mako_geli_gas::WORKFLOW_NAME,
            move |current, fv| {
                use mako_engine::workflow::Workflow as _;
                let cmd = GasSupplierChangeCommand::SendeMeldung(Box::new(domain_cmd));
                let out = GeliGasSupplierChangeWorkflow::handle(current, cmd.clone())
                    .map_err(|e| DispatchError::Engine(e.into()))?;
                super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
                Ok(cmd)
            },
        )
        .await;
    }
    spawn_meldung_process::<mako_geli_gas::GeliGasZuordnungsmeldungWorkflow>(
        state,
        mako_geli_gas::GAS_ZUORDNUNGSMELDUNG_WORKFLOW_NAME,
        &malo_id,
        domain_cmd,
    )
    .await
}

pub(super) fn cmd_gas_decommission<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_decommission_notice(state, payload))
}

/// AWH GeLi Gas 1.2 ch. 2.3 pp. 29–30: the GNB addresses each assigned current or future LF.
async fn issue_decommission_notice(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::lieferbeginn::GasDecommissioning;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        distribution_grid_order: String,
        malo_id: MaloId,
        supplier: rubo4e::identifiers::MarktpartnerId,
        end: String,
        balancing_end: Option<String>,
    }
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let day = super::eog_stammdaten::stichtag(&body.end)?;
    let previous = day
        .previous_day()
        .ok_or_else(|| invalid("invalid Gas end date"))?;
    let order = body.distribution_grid_order.trim();
    let point = body.malo_id.as_ref();
    let peer: &str = body.supplier.as_ref();
    let nb = state.own_mp_id(&["GNB"], "")?;
    if order.is_empty() || peer == nb || peer.starts_with("99") {
        return Err(invalid(
            "expected a distribution-grid decommissioning order and its addressed Gas supplier",
        ));
    }
    let record = super::eog_stammdaten::lesen(state, point, previous).await?;
    if record.sparte != mako_markt::domain::Sparte::Gas
        || record.bilanzierung.is_some() && body.balancing_end.is_none()
    {
        return Err(invalid(
            "44007 requires a Gas MaLo and the balancing end when balancing takes place",
        ));
    }
    let supply = state
        .marktd_client
        .as_ref()
        .ok_or_else(|| {
            DispatchError::MarktdUnavailable("marktd is required for the dated assignments".into())
        })?
        .get_versorgung(point)
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
        .ok_or_else(|| invalid("missing GNB supply record"))?;
    if supply.malo_id.as_ref() != point
        || supply.nb_mp_id != nb
        || !supply.bestaetigte_ab(previous).any(|a| a.lf_mp_id == peer)
    {
        return Err(invalid(
            "the addressee has no confirmed current or future assignment on this GNB's MaLo",
        ));
    }
    let wire_day = |day: time::Date| day.to_string().replace('-', "");
    let end = wire_day(day);
    let balancing_end = body
        .balancing_end
        .as_deref()
        .map(super::eog_stammdaten::stichtag)
        .transpose()?
        .map(wire_day);
    let issued = mako_engine::registry::reference_tag(&serde_json::json!([
        "gas-decommissioning-order",
        nb,
        point,
        peer,
        order
    ]));
    let locks = crate::ingest_dispatcher::business_key_locks();
    let _guard = locks.acquire(&issued).await;
    if let Some(known) = super::correlated_owner(state, &issued, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: point.into(),
        });
    }
    let tx = super::vorgangsnummer::neu("END");
    let base = crate::orchestrator::market_reference::gas_reply_key(44007, &nb, peer, "E02", &tx);
    let accept = crate::orchestrator::market_reference::gas_decommission_reply(
        &base,
        point,
        Some(&end),
        balancing_end.as_deref(),
    );
    let refuse =
        crate::orchestrator::market_reference::gas_decommission_reply(&base, point, None, None);
    let command = GasSupplierChangeCommand::InitiateGnbProcess {
        pid: Pruefidentifikator::new(44007).map_err(DispatchError::InvalidPayload)?,
        sender: MarktpartnerCode::new(nb),
        receiver: MarktpartnerCode::new(peer),
        malo_id: MaLo::new(point),
        document_date: wire_day(mako_fristen::heute()),
        process_date: end,
        message_ref: MessageRef::new(tx),
        transaktionsgrund: Some("Z33".into()),
        bilanzierungsbeginn: None,
        stammdaten: mako_engine::payload::Stammdaten::default(),
        decommissioning: Some(GasDecommissioning {
            distribution_grid_order: order.into(),
            balancing_end,
        }),
        abmeldungsanfrage: None,
    };
    let fv = latest_format_version();
    let preview = GeliGasSupplierChangeWorkflow::handle(
        &mako_geli_gas::GasSupplierChangeState::New,
        command.clone(),
    )
    .map_err(|e| invalid(&e.to_string()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &preview.outbox)?;
    let process_id = spawn_process::<GeliGasSupplierChangeWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(mako_geli_gas::WORKFLOW_NAME, fv),
        command,
        &[],
        &[&issued, &accept, &refuse],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_gas_master_data_inquiry<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_gas_master_data_inquiry(state, payload))
}

async fn issue_gas_master_data_inquiry(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::stammdatenaenderung::{
        GasAnfrageData, GasStammdatenCommand, GeliGasStammdatenaenderungWorkflow, WORKFLOW_NAME,
        antwort_for_anfrage, forwarded_inquiry, inquiry_roles,
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
        #[serde(default, deserialize_with = "super::present_selector")]
        upstream_process_id: Option<ProcessId>,
    }
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Utilmd,
        edi_energy::ReleaseTrack::Gas,
    )?;
    let (issuer_role, peer_role) =
        inquiry_roles(pid.as_u32()).ok_or_else(|| invalid("expected a G8–G10 original inquiry"))?;
    let (sender, peer) = crate::adapters::message_parties(&msg)
        .ok_or_else(|| invalid("expected one sender and addressee"))?;
    let edi_energy::AnyMessage::Utilmd(u) = &msg else {
        return Err(invalid("expected UTILMD Gas"));
    };
    let [tx] = u.transactions() else {
        return Err(invalid("expected one inquiry SG4"));
    };
    let acts_as_issuer = ROLLE
        .try_with(|role| {
            role.as_ref() == issuer_role || (issuer_role == "GMSB" && role.as_ref() == "MSB")
        })
        .unwrap_or_else(|_| {
            state
                .configured_marktrollen
                .iter()
                .any(|r| r == issuer_role || (issuer_role == "GMSB" && r == "MSB"))
        });
    if !acts_as_issuer
        || state.parties.mp_id_for_role(issuer_role) != Some(sender)
        || sender == peer
        || peer.starts_with("99")
        || state
            .parties
            .ahb_rolle(peer)
            .is_some_and(|role| role != peer_role)
        || state.parties.sparte_of(peer) == Some(crate::party_registry::RoleSparte::Strom)
        || u.bgm().is_none_or(|b| b.document_code != "E03")
        || tx.ide.qualifier != "24"
    {
        return Err(invalid(
            "the inquiry must identify its configured Gas issuer and addressed role",
        ));
    }
    let transaction = tx
        .vorgangsnummer()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("missing original SG4 IDE"))?;
    let point = tx
        .meldepunkt()
        .ok_or_else(|| invalid("missing original SG5 LOC+172"))?;
    let day = |q| {
        crate::adapters::prozesstag(
            crate::adapters::sg4_dtm(Some(tx), q),
            mako_fristen::Sparte::Gas,
        )
        .map_err(|e| invalid(&e.to_string()))
    };
    let response =
        antwort_for_anfrage(pid.as_u32()).ok_or_else(|| invalid("missing response column"))?;
    let original = GasAnfrageData {
        forwarded_data: crate::adapters::gas_forwarded_data(u, pid.as_u32())?,
        requester: MarktpartnerCode::new(sender),
        owner: MarktpartnerCode::new(peer),
        location_id: mako_engine::types::MaLo::new(point),
        anfrage_pid: mako_engine::types::Pruefidentifikator::new(pid.as_u32())
            .map_err(|e| invalid(&e))?,
        antwort_pid: mako_engine::types::Pruefidentifikator::new(response)
            .map_err(|e| invalid(&e))?,
        vorgangsnummer: Some(transaction.into()),
        aenderungsdatum: day("157")?.ok_or_else(|| invalid("missing SG4 DTM+157"))?,
        vertragsbeginn: day("92")?,
        transaktionsgrund: Some(
            tx.transaktionsgrund()
                .ok_or_else(|| invalid("missing SG4 STS+7"))?
                .grund,
        ),
        angefragt: crate::adapters::angefragte_gruppen(tx),
    };
    let document = mako_engine::payload::CompleteUtilmdPayload {
        pid: pid.as_u32(),
        sender: sender.into(),
        receiver: peer.into(),
        vorgangsnummer: transaction.into(),
        nachricht: body.message,
    };
    let command = GasStammdatenCommand::IssueInquiry {
        inquiry: Box::new(original),
        document: Box::new(document),
    };
    let key = mako_engine::registry::reference_tag(&serde_json::json!([
        "gas-issued-inquiry",
        sender,
        peer,
        transaction
    ]));
    let locks = crate::ingest_dispatcher::business_key_locks();
    let _guard = locks.acquire(&key).await;
    if let Some(known) = super::correlated_owner(state, &key, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let replies = [
        Some(response),
        match pid.as_u32() {
            44143 => Some(44146),
            44150 => Some(44152),
            44162 => Some(44164),
            44180 => Some(44182),
            _ => None,
        },
    ];
    let mut keys = vec![key];
    keys.extend(replies.into_iter().flatten().map(|r| {
        crate::orchestrator::market_reference::gas_reply_key(r, sender, peer, "E03", transaction)
    }));
    match (forwarded_inquiry(pid.as_u32()), body.upstream_process_id) {
        (None, None) => {
            let keys: Vec<_> = keys.iter().map(String::as_str).collect();
            let process_id = spawn_process::<GeliGasStammdatenaenderungWorkflow>(
                &state.store,
                state.tenant_id,
                WorkflowId::new(WORKFLOW_NAME, latest_format_version()),
                command,
                &[],
                &keys,
            )
            .await?;
            Ok(DispatchOutcome::Spawned { process_id })
        }
        (Some(_), Some(parent)) => {
            let identity =
                find_correlated_identity(state, point, WORKFLOW_NAME, Some(parent)).await?;
            let forwarded = format!("gas-forwarded-inquiry:{parent}");
            let _guard = locks.acquire(&forwarded).await;
            if !state
                .store
                .as_process_registry()
                .lookup_correlated(state.tenant_id, &forwarded)
                .await?
                .is_empty()
            {
                return Err(invalid(
                    "the original supplier inquiry already has a forwarded transaction",
                ));
            }
            keys.push(forwarded);
            let keys: Vec<_> = keys.iter().map(String::as_str).collect();
            dispatch_to_identity::<GeliGasStammdatenaenderungWorkflow, _>(
                state,
                identity,
                &keys,
                || command,
            )
            .await
        }
        _ => Err(invalid(
            "only distributor inquiries 44147 and 44165 require upstream_process_id",
        )),
    }
}

/// Body of `geli.stammdaten.anfrage.beantworten`.
///
/// The NB's Antworten (44142, 44157, 44181/44182) read their Stammdaten from
/// marktd and take nothing else. The Lieferant's (44138, 44151/44152) restate
/// the LF's own facts, which only the LF holds, so its command states the
/// ones the Anfrage filled; a field the Antwort does not carry is refused.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StammdatenAnfrageAntwortBody {
    /// Selects one received inquiry when several address the same location.
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    /// The Marktlokation the Anfrage named as its Meldepunkt; the process is
    /// found by it. Exactly one of `malo_id` and `melo_id`.
    #[serde(default, deserialize_with = "super::present_selector")]
    malo_id: Option<String>,
    /// The Messlokation the Anfrage named, where its column formats the
    /// Meldepunkt as a Zählpunktbezeichnung — the MSB's 44140 and the LF's
    /// 44162 (UTILMD AHB Gas 1.2 Kap. 5.12.1, S. 149; Kap. 5.12.7, `[951]`).
    /// The process is found by it, and the Marktlokation whose Stammdaten
    /// answer it is the one marktd assigns it to on the Änderungsdatum.
    #[serde(default, deserialize_with = "super::present_selector")]
    melo_id: Option<String>,
    /// `SG4 STS+E01` DE 9013 — a code of the Antwort column's Codeliste
    /// (`mako_geli_gas::stammdatenaenderung::ANFRAGE_ANTWORTEN`): `ZG2`
    /// „Gültiges Ergebnis nach der Datenprüfung", `ZG0`, `ZG4` or `ZJ5` where
    /// that list publishes them. On a family with its own Ablehnung PID the
    /// code picks it (`ZJ5` → 44182, `ZG0` on a 44150 → 44152).
    antwort_code: String,
    /// 44138: `SG6 DTM+Z20` Abrechnungsintervall des LF — 1, 3, 6 or 12.
    #[serde(default)]
    abrechnungsintervall_monate: Option<u8>,
    /// 44138: `SG10 CCI+++Z15`/`Z18` Gruppenzuordnung nach EnWG.
    #[serde(default)]
    haushaltskunde: Option<bool>,
    /// 44138: `SG12 NAD+Z09` Kunde des LF, and with its `anschrift` the
    /// `NAD+Z04` Korrespondenzanschrift.
    #[serde(default)]
    kunde: Option<mako_markt::utilmd_stammdaten::Kunde>,
    /// 44151: `SG10 CCI+Z19` Bilanzkreis.
    #[serde(default)]
    bilanzkreis: Option<String>,
}

impl StammdatenAnfrageAntwortBody {
    /// The LF facts the body states, by field name.
    fn lf_felder(&self) -> Vec<&'static str> {
        [
            (
                "abrechnungsintervall_monate",
                self.abrechnungsintervall_monate.is_some(),
            ),
            ("haushaltskunde", self.haushaltskunde.is_some()),
            ("kunde", self.kunde.is_some()),
            ("bilanzkreis", self.bilanzkreis.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, set)| set.then_some(name))
        .collect()
    }
}

pub(super) fn cmd_geli_stammdaten_anfrage_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_stammdaten_anfrage_antwort(s, p))
}

/// The Verantwortlicher answers an inbound **Anfrage zur Stammdatenänderung**
/// (UTILMD AHB Gas 1.2 Kap. 5.12) with the Antwort column the code selects
/// ([`mako_geli_gas::stammdatenaenderung::anfrage_antwort`]): the code must be
/// published by that column's Codeliste, and the column fixes the PID.
///
/// | Anfrage | Antwort | Stammdaten |
/// |---|---|---|
/// | 44139 / 44140 → NB | 44142 (`G_0031` / `G_0069`) | marktd on the Änderungsdatum, each group the Anfrage filled ([`super::eog_stammdaten::gas_44142`]) |
/// | 44156 → NB | 44157 (`G_0034`) | marktd's Prognosegrundlage ([`super::eog_stammdaten::gas_44157`]) |
/// | 44180 → NB | 44181 (`G_0035`) / 44182 (`G_0036`) | marktd's Messlokationen ([`super::eog_stammdaten::gas_malo_struktur`]) |
/// | 44137 → LF | 44138 (`G_0040`) | the LF's own facts, stated by the command ([`super::eog_stammdaten::lf_44138`]) |
/// | 44150 → LF | 44151 (`G_0038`) / 44152 (`G_0039`) | the LF's Bilanzkreis, stated by the command ([`super::eog_stammdaten::lf_44151`]) |
///
/// On `ZG2` an Antwort carries „die zum Änderungsdatum gültigen Stammdaten …
/// Hierbei ist es unerheblich, ob die aus der Anfrage enthaltenen Stammdaten
/// vom Verantwortlichen übernommen wurden oder nicht" (EBD 4.3, S. 742), on
/// `ZG4` „die zum angefragten Datum gültigen Stammdaten" (S. 743); a refusal
/// carries none. A fact marktd does not hold refuses the command naming it
/// (`422`), an unreachable marktd refuses it (`503`), and a fact of the LF's
/// own the command does not state refuses it naming the field; nothing is
/// written, so the process keeps waiting and its 10-WT Antwort window (AWH
/// GeLi Gas V1.2 Kap. 4.4.2 Nr. 2) lapses into `FristAbgelaufen` if no answer
/// follows. The rendered Antwort is checked against its profile before
/// anything is written.
///
/// Not assembled, and refused `501` naming the PID: the NB's 44163/44164 as
/// Verteiler of a 44162 (Kap. 5.12.7), which answer after the MSB's 44167 to
/// the 44165 the NB forwards.
async fn dispatch_geli_stammdaten_anfrage_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::stammdatenaenderung::{
        DATEN_CODES, WORKFLOW_NAME, anfrage_antwort, anfrage_antworten,
    };
    use mako_geli_gas::{GasStammdatenState, GeliGasStammdatenaenderungWorkflow};

    let body: StammdatenAnfrageAntwortBody = mako_service::json_from_value(payload.clone())
        .map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "geli.stammdaten.anfrage.beantworten payload: {e}"
            ))
        })?;
    // The Meldepunkt the process is keyed on, and whether it is a
    // Messlokation whose Marktlokation marktd has to name.
    let (meldepunkt, ueber_melo) = match (&body.malo_id, &body.melo_id) {
        (Some(malo), None) => (
            extract_malo_id(&serde_json::json!({ "malo_id": malo }))?.to_string(),
            false,
        ),
        (None, Some(melo)) => (
            super::extract_melo_id(&serde_json::json!({ "melo_id": melo }))?.to_string(),
            true,
        ),
        _ => {
            return Err(DispatchError::InvalidPayload(
                "name the Anfrage's Meldepunkt as exactly one of malo_id and melo_id".to_owned(),
            ));
        }
    };
    let antwort_code = body.antwort_code.trim().to_owned();

    let identity =
        find_correlated_identity(state, &meldepunkt, WORKFLOW_NAME, body.process_id).await?;
    let current =
        mako_engine::process::Process::<GeliGasStammdatenaenderungWorkflow, _>::from_identity(
            Arc::clone(&state.store),
            identity.clone(),
        )
        .state()
        .await?;
    let GasStammdatenState::AnfrageOffen(anfrage) = current.offen() else {
        return Err(DispatchError::InvalidPayload(format!(
            "the Gas Stammdaten process on {meldepunkt} holds no open Anfrage zur \
             Stammdatenänderung (state {})",
            current.label()
        )));
    };
    let anfrage_pid = anfrage.anfrage_pid.as_u32();
    let recipient_role =
        mako_geli_gas::stammdatenaenderung::inquiry_roles(anfrage_pid).map(|(_, role)| role);
    let acting = |role: &str| {
        crate::party_registry::ahb_rolle(role) == recipient_role
            && state.parties.mp_id_for_role_or_sole(role) == Some(anfrage.owner.as_str())
    };
    if !ROLLE
        .try_with(|role| acting(role))
        .unwrap_or_else(|_| state.configured_marktrollen.iter().any(|r| acting(r)))
    {
        return Err(DispatchError::InvalidPayload(
            "the answering Gas role must own the addressed inquiry".into(),
        ));
    }

    let Some((spalte, _)) = anfrage_antwort(anfrage_pid, &antwort_code) else {
        let spalten: Vec<String> = anfrage_antworten(anfrage_pid)
            .map(|r| format!("{} ({})", r.codeliste, r.antwort_pid))
            .collect();
        if spalten.is_empty() {
            return Err(DispatchError::NotImplemented(format!(
                "the Antwort {} to an Anfrage {anfrage_pid} is not assembled — the NB answers a \
                 44162 as Verteiler after the MSB's 44167 to the 44165 it forwards (UTILMD AHB \
                 Gas 1.2 Kap. 5.12.7)",
                anfrage.antwort_pid
            )));
        }
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is published by no Codeliste the Anfrage \
             {anfrage_pid} is answered from — {} (UTILMD AHB Gas 1.2 Kap. 5.12, SG4 STS 1131)",
            spalten.join(", ")
        )));
    };
    let lf_antwort = matches!(spalte.antwort_pid, 44_138 | 44_151 | 44_152);
    let gestellt = body.lf_felder();
    if !lf_antwort && !gestellt.is_empty() {
        return Err(DispatchError::InvalidPayload(format!(
            "the Antwort {} reads its Stammdaten from marktd — {} is a fact of a Lieferant's \
             Antwort (44138/44151) and is not carried",
            spalte.antwort_pid,
            gestellt.join(", ")
        )));
    }
    if let Some(m) = body.abrechnungsintervall_monate
        && !mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE.contains(&m)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "abrechnungsintervall_monate {m} — UTILMD MIG Gas G1.2 S. 55 admits 1, 3, 6 or 12 \
             (SG6 DTM+Z20, DE 2379 802)"
        )));
    }
    let traegt_daten = DATEN_CODES.contains(&antwort_code.as_str());
    let lf = super::eog_stammdaten::LfAnfrageFakten {
        abrechnungsintervall_monate: body.abrechnungsintervall_monate,
        haushaltskunde: body.haushaltskunde,
        kunde: body.kunde.as_ref(),
        bilanzkreis: body.bilanzkreis.as_deref(),
    };

    let stammdaten = match spalte.antwort_pid {
        // The NB's: marktd's record on the Änderungsdatum, for the Meldepunkt
        // or — where it is a Messlokation — the Marktlokation marktd assigns
        // it to on that day.
        44_142 | 44_157 if traegt_daten => {
            let stichtag = super::eog_stammdaten::stichtag(&anfrage.aenderungsdatum)?;
            let malo_id = if ueber_melo {
                malo_der_melo(state, &meldepunkt, stichtag).await?
            } else {
                meldepunkt.clone()
            };
            let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
            if spalte.antwort_pid == 44_142 {
                super::eog_stammdaten::gas_44142(&record, &anfrage.angefragt)?
            } else {
                super::eog_stammdaten::gas_44157(&record)?
            }
        }
        // `[590]` on both columns: the Messlokationen, whatever the code.
        44_181 | 44_182 => {
            let stichtag = super::eog_stammdaten::stichtag(&anfrage.aenderungsdatum)?;
            let record = super::eog_stammdaten::lesen(state, &meldepunkt, stichtag).await?;
            super::eog_stammdaten::gas_malo_struktur(&record)
        }
        // The LF's: its own facts.
        44_138 if traegt_daten => {
            super::eog_stammdaten::lf_44138(&meldepunkt, &anfrage.angefragt, &lf)?
        }
        44_151 => super::eog_stammdaten::lf_44151(&anfrage.angefragt, &lf)?,
        _ => mako_engine::payload::Stammdaten::default(),
    };

    dispatch_to_identity_in_version::<GeliGasStammdatenaenderungWorkflow, _>(
        state,
        identity,
        &[],
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let cmd = mako_geli_gas::GasStammdatenCommand::SendAnfrageAntwort {
                antwort_code,
                stammdaten,
            };
            let out = GeliGasStammdatenaenderungWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// The Marktlokation marktd assigns the Messlokation `melo_id` to on
/// `stichtag` — the one whose Stammdaten answer an Anfrage keyed on the
/// Messlokation. Refused naming the Messlokation when marktd assigns it to
/// none, or to more than one, on that day: either way no single record is the
/// answer.
async fn malo_der_melo(
    state: &CommandsApiState,
    melo_id: &str,
    stichtag: time::Date,
) -> Result<String, DispatchError> {
    use mako_markt::domain::Lokationstyp;
    let marktd = state.marktd_client.as_deref().ok_or_else(|| {
        DispatchError::MarktdUnavailable(
            "no [marktd] client is configured — the Marktlokation of the Messlokation cannot \
             be read"
                .to_owned(),
        )
    })?;
    let tag = stichtag.to_string();
    let edges = marktd
        .get_lokationen(melo_id, "melo", Some(&tag))
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?;
    let mut malos: Vec<String> = edges
        .into_iter()
        .filter_map(|e| match (e.von_typ, e.nach_typ) {
            (Lokationstyp::Malo, Lokationstyp::Melo) if e.nach_id == melo_id => Some(e.von_id),
            (Lokationstyp::Melo, Lokationstyp::Malo) if e.von_id == melo_id => Some(e.nach_id),
            _ => None,
        })
        .collect();
    malos.sort();
    malos.dedup();
    match malos.as_slice() {
        [malo] => Ok(malo.clone()),
        _ => Err(DispatchError::StammdatenUnvollstaendig {
            malo_id: melo_id.to_owned(),
            fehlend: vec![format!(
                "the one Marktlokation of Messlokation {melo_id} on {tag} — marktd assigns it \
                 to {}",
                if malos.is_empty() {
                    "none".to_owned()
                } else {
                    malos.join(", ")
                }
            )],
        }),
    }
}

pub(super) fn cmd_geli_stammdaten_aenderung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_stammdaten_aenderung_antwort(s, p))
}

/// The Berechtigter answers an inbound **Stammdatenänderung** (UTILMD AHB Gas
/// 1.2 Kap. 5.10–5.11) — „Die berechtigten Marktpartner antworten mit dem
/// Prüfidentifikator 44115" to the NB's 44112 / 44113 (Kap. 5.10.1, S. 97),
/// „Unverzüglich, spätestens jedoch bis zum Ablauf des 10. WT nach Eingang der
/// Änderung" (AWH GeLi Gas V1.2 Kap. 4.3.2 Nr. 2 / 4, S. 78).
///
/// The Änderung the process holds fixes the Antwort PID and its Codeliste
/// ([`mako_geli_gas::stammdatenaenderung::antwort_codeliste`]); a code that
/// list does not publish is refused naming the list and what it publishes. The
/// rendered Antwort is held against its profile before anything is written.
async fn dispatch_geli_stammdaten_aenderung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::stammdatenaenderung::WORKFLOW_NAME;
    use mako_geli_gas::{GasStammdatenState, GeliGasStammdatenaenderungWorkflow};
    use mako_markt::commands::{
        GELI_STAMMDATEN_AENDERUNG_BEANTWORTEN, GeliStammdatenAenderungBeantworten,
    };

    let body: GeliStammdatenAenderungBeantworten = mako_service::json_from_value(payload.clone())
        .map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "{GELI_STAMMDATEN_AENDERUNG_BEANTWORTEN} payload: {e}"
        ))
    })?;
    let process_id = ProcessId::from_uuid(body.process_id);
    let antwort_code = body.antwort_code.trim().to_owned();
    dispatch_to_process_in_version::<GeliGasStammdatenaenderungWorkflow, _>(
        state,
        &process_id.to_string(),
        WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let GasStammdatenState::ValidationPassed(change) = current.offen() else {
                return Err(DispatchError::InvalidPayload(format!(
                    "process {process_id} has no received change awaiting an answer (state {})",
                    current.label()
                )));
            };
            let owns_recipient = |role: &str| {
                state.parties.mp_id_for_role_or_sole(role) == Some(change.receiver.as_str())
            };
            if !ROLLE
                .try_with(|role| owns_recipient(role))
                .unwrap_or_else(|_| {
                    state
                        .configured_marktrollen
                        .iter()
                        .any(|r| owns_recipient(r))
                })
            {
                return Err(DispatchError::InvalidPayload(
                    "the answering party must own the addressed change".into(),
                ));
            }
            let cmd = mako_geli_gas::GasStammdatenCommand::SendAntwort { antwort_code };
            let out = GeliGasStammdatenaenderungWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

pub(super) fn cmd_geli_stammdaten_aenderung_senden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_stammdaten_aenderung_senden(s, p))
}

/// The groups a nicht bilanzierungsrelevante Änderung carries, by PID, and the
/// role that sends it: the NB's 44112 (UTILMD AHB Gas 1.2 Kap. 5.10.1, S.
/// 97–110) the groups of the Marktlokation marktd holds — no Turnusablesung,
/// whose `SG6 RFF+Z19` the column does not list —, the LF's 44109 (Kap.
/// 5.11.3, S. 120–123) its Abrechnungsintervall, Gruppenzuordnung, Kunde and
/// Korrespondenzanschrift.
fn aenderung_gruppen(
    pid: u32,
) -> Option<(&'static str, &'static [mako_geli_gas::AngefragteGruppe])> {
    use mako_geli_gas::AngefragteGruppe as G;
    match pid {
        44_112 => Some((
            "GNB",
            &[
                G::TerminNetznutzungsabrechnung,
                G::Netznutzungsabrechnungsintervall,
                G::Marktgebiet,
                G::Druckebene,
                G::Netznutzung,
                G::ObisDaten,
                G::Konzessionsabgabe,
                G::Gemeinderabatt,
                G::ZugeordneteMarktpartner,
                G::Gasqualitaet,
                G::Marktlokationsanschrift,
            ],
        )),
        44_109 => Some((
            "LFG",
            &[
                G::AbrechnungsintervallLf,
                G::Gruppenzuordnung,
                G::KundeDesLf,
                G::KorrespondenzanschriftKundeLf,
            ],
        )),
        _ => None,
    }
}

/// The Änderungen that carry their data whole, and the role that sends each:
/// the NB's bilanzierungsrelevante 44123, whose `SG8` „Daten der
/// Marktlokation" is Muss with the Prognosegrundlage and what it implies
/// (UTILMD AHB Gas 1.2 Kap. 5.11.1, S. 114–116); the NB's 44175, which lists
/// the Marktlokation and every Messlokation of its new structure (Kap. 5.11.2,
/// S. 119, `[590]`); the LF's bilanzierungsrelevante 44120, whose `SG8` is
/// Muss with the Bilanzkreis (Kap. 5.11.4, S. 127).
fn ganze_aenderung(pid: u32) -> Option<&'static str> {
    match pid {
        44_123 | 44_175 => Some("GNB"),
        44_120 => Some("LFG"),
        _ => None,
    }
}

/// The Verantwortlicher sends a **Stammdatenänderung**: the NB's with
/// marktd's record on the Änderungsdatum, the LF's with the facts its command
/// states. On a nicht bilanzierungsrelevante 44112 / 44109 each data group is
/// sent „Wenn Wert innerhalb SG bzw. Segment geändert wird" (`[92]`), so the
/// command names the changed groups and is refused naming none.
///
/// The bilanzierungsrelevante 44123 carries marktd's Prognosegrundlage and
/// what it implies, the 44175 every Messlokation of the Marktlokation
/// ([`ganze_aenderung`]), the LF's 44120 its Bilanzkreis — each whole, named
/// by no group. The other Änderung PIDs are refused `501` naming the PID: the
/// MSB's 44116 / 44117 / 44159 / 44160 and the NB's 44113 to the MSB.
async fn dispatch_geli_stammdaten_aenderung_senden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::stammdatenaenderung::{ANTWORT_WINDOW_LABEL, WORKFLOW_NAME};
    use mako_geli_gas::{
        AngefragteGruppe, GasStammdatenCommand, GasStammdatenState,
        GeliGasStammdatenaenderungWorkflow,
    };
    use mako_markt::commands::{GELI_STAMMDATEN_AENDERUNG_SENDEN, GeliStammdatenAenderungSenden};

    let body: GeliStammdatenAenderungSenden = mako_service::json_from_value(payload.clone())
        .map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "{GELI_STAMMDATEN_AENDERUNG_SENDEN} payload: {e}"
            ))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let ganz = ganze_aenderung(body.pid);
    let Some((rolle, zulaessig)) = aenderung_gruppen(body.pid).or(ganz.map(|r| (r, &[][..])))
    else {
        return Err(DispatchError::NotImplemented(format!(
            "an Änderung {} is not assembled — makod sends the NB's 44112, 44123 and 44175 and \
             the LF's 44109 and 44120 (UTILMD AHB Gas 1.2 Kap. 5.10.1, 5.11.1–5.11.4)",
            body.pid
        )));
    };
    if !state.configured_marktrollen.iter().any(|r| r == rolle) {
        return Err(DispatchError::InvalidPayload(format!(
            "an Änderung {} is sent by the {rolle}, which this deployment is not",
            body.pid
        )));
    }
    let mut gruppen = Vec::new();
    for name in &body.gruppen {
        let gruppe: AngefragteGruppe =
            serde_json::from_value(serde_json::Value::String(name.clone())).map_err(|_| {
                DispatchError::InvalidPayload(format!("gruppen: {name:?} names no data group"))
            })?;
        if !zulaessig.contains(&gruppe) {
            return Err(DispatchError::InvalidPayload(format!(
                "gruppen: {name} is not a group of the {} column",
                body.pid
            )));
        }
        gruppen.push(gruppe);
    }
    if gruppen.is_empty() && ganz.is_none() {
        return Err(DispatchError::InvalidPayload(format!(
            "gruppen is empty — an Änderung {} sends the groups whose value changed (UTILMD AHB \
             Gas 1.2, Bedingung [92])",
            body.pid
        )));
    }
    let stichtag = super::eog_stammdaten::stichtag(&body.aenderungsdatum)?;
    super::eog_stammdaten::stichtag(&body.vertragsbeginn)?;
    if body.bilanzkreis.is_some() && body.pid != 44_120 {
        return Err(DispatchError::InvalidPayload(format!(
            "bilanzkreis is a fact of the LF's 44120 and is not carried on a {}",
            body.pid
        )));
    }

    let lf_felder = [
        (
            "abrechnungsintervall_monate",
            body.abrechnungsintervall_monate.is_some(),
        ),
        ("haushaltskunde", body.haushaltskunde.is_some()),
        ("kunde", body.kunde.is_some()),
    ];
    let stammdaten = if rolle == "GNB" {
        if let Some((feld, _)) = lf_felder.iter().find(|(_, gesetzt)| *gesetzt) {
            return Err(DispatchError::InvalidPayload(format!(
                "the {} reads its Stammdaten from marktd — {feld} is a fact of the LF's 44109 \
                 and is not carried",
                body.pid
            )));
        }
        let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
        match body.pid {
            44_123 => super::eog_stammdaten::gas_44157(&record)?,
            44_175 => super::eog_stammdaten::gas_malo_struktur(&record),
            _ => super::eog_stammdaten::gas_44112(&record, &gruppen)?,
        }
    } else if body.pid == 44_120 {
        if let Some((feld, _)) = lf_felder.iter().find(|(_, gesetzt)| *gesetzt) {
            return Err(DispatchError::InvalidPayload(format!(
                "the 44120 carries the Bilanzkreis alone — {feld} is a fact of the LF's 44109"
            )));
        }
        super::eog_stammdaten::lf_44151(
            &[AngefragteGruppe::Bilanzkreis],
            &super::eog_stammdaten::LfAnfrageFakten {
                abrechnungsintervall_monate: None,
                haushaltskunde: None,
                kunde: None,
                bilanzkreis: Some(body.bilanzkreis.as_deref().unwrap_or_default()),
            },
        )?
    } else {
        if let Some(m) = body.abrechnungsintervall_monate
            && !mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE.contains(&m)
        {
            return Err(DispatchError::InvalidPayload(format!(
                "abrechnungsintervall_monate {m} — UTILMD MIG Gas G1.2 S. 55 admits 1, 3, 6 or \
                 12 (SG6 DTM+Z20, DE 2379 802)"
            )));
        }
        super::eog_stammdaten::lf_44138(
            malo_id.as_str(),
            &gruppen,
            &super::eog_stammdaten::LfAnfrageFakten {
                abrechnungsintervall_monate: body.abrechnungsintervall_monate,
                haushaltskunde: body.haushaltskunde,
                kunde: body.kunde.as_ref(),
                bilanzkreis: None,
            },
        )?
    };

    let pid = Pruefidentifikator::new(body.pid).map_err(DispatchError::InvalidPayload)?;
    let sender = state.own_mp_id(
        &[if matches!(body.pid, 44_109 | 44_120) {
            "LFG"
        } else {
            "GNB"
        }],
        "",
    )?;
    let transaction = super::vorgangsnummer::neu("T");
    let (reply_pid, _) = mako_geli_gas::stammdatenaenderung::antwort_for(body.pid)
        .ok_or_else(|| DispatchError::InvalidPayload("unknown Änderung PID".into()))?;
    let reply_key = crate::orchestrator::market_reference::gas_reply_key(
        reply_pid,
        &sender,
        body.empfaenger_mp_id.trim(),
        "E03",
        &transaction,
    );
    let domain_cmd = GasStammdatenCommand::SendAenderung {
        vorgangsnummer: transaction,
        pid,
        sender: MarktpartnerCode::new(sender),
        receiver: MarktpartnerCode::new(body.empfaenger_mp_id.trim()),
        location_id: malo_id.clone(),
        aenderungsdatum: body.aenderungsdatum.clone(),
        vertragsbeginn: body.vertragsbeginn.clone(),
        stammdaten,
    };
    {
        use mako_engine::workflow::Workflow as _;
        let out = GeliGasStammdatenaenderungWorkflow::handle(
            &GasStammdatenState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    let occupancy = find_occupying_process::<GeliGasStammdatenaenderungWorkflow>(
        state,
        malo_id.as_str(),
        WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    // The Berechtigter answers „bis zum Ablauf des 10. WT nach Eingang der
    // Änderung" (AWH GeLi Gas V1.2 Kap. 4.3.2 Nr. 2, S. 78); the window is
    // counted from the send.
    let due_at = mako_fristen::deadline_at_werktage(
        time::OffsetDateTime::now_utc(),
        mako_fristen::antwort::STAMMDATEN_ANTWORT_WERKTAGE_GAS,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let process_id = spawn_process::<GeliGasStammdatenaenderungWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, latest_format_version()),
        domain_cmd,
        &[(ANTWORT_WINDOW_LABEL, due_at)],
        &[malo_id.as_str(), &reply_key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_gas_metering_point<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_electricity_metering_point_request(s, p))
}

async fn issue_electricity_metering_point_request(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::datenabruf::{ANTWORT_WINDOW_LABEL, WORKFLOW_NAME};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
    }
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Orders,
        edi_energy::ReleaseTrack::Short,
    )?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let ((sender, receiver), document) = crate::adapters::message_parties(&msg)
        .zip(crate::adapters::document_number(&msg))
        .ok_or_else(|| invalid("17104 requires a unique BGM and addressed parties"))?;
    if pid.as_u32() != 17104
        || state.parties.mp_id_for_role("GMSB") != Some(sender)
        || sender == receiver
        || receiver.starts_with("98")
        || state
            .parties
            .ahb_rolle(receiver)
            .is_some_and(|role| role != "NB")
        || state.parties.sparte_of(receiver) == Some(crate::party_registry::RoleSparte::Gas)
    {
        return Err(invalid(
            "expected ORDERS 17104 from the configured gas MSB to an electricity NB",
        ));
    }
    // ORDERS AHB 1.1b ch. 4.1.4, p. 21, [13]/[64]: identify the electricity
    // Messlokation by its point or by its address.
    let mut party = None;
    let mut point = None;
    let mut address = false;
    for segment in msg.segments() {
        if segment.tag == "NAD" {
            party = segment.component_str(0, 0);
            if party == Some("Z03") {
                let present = |i| {
                    segment
                        .component_str(i, 0)
                        .is_some_and(|s| !s.trim().is_empty())
                };
                if address || !(present(2) || present(4)) || ![5, 7, 8].into_iter().all(present) {
                    return Err(invalid(
                        "expected a complete electricity Messlokation address",
                    ));
                }
                address = true;
            }
        } else if segment.tag == "LOC" && segment.component_str(0, 0) == Some("172") {
            if party != Some("DP") || point.is_some() {
                return Err(invalid(
                    "expected one electricity Messlokation under NAD+DP",
                ));
            }
            point = Some(
                segment
                    .component_str(1, 0)
                    .and_then(|v| MeloId::new(v).ok())
                    .map(String::from)
                    .ok_or_else(|| invalid("invalid electricity Messlokation"))?,
            );
        }
    }
    if point.is_none() && !address {
        return Err(invalid(
            "17104 requires the electricity Messlokation or its address",
        ));
    }
    let key = mako_service::market_reference::document_key(17104, sender, receiver, document);
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    if let Some(known) = super::correlated_owner(state, &key, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let command = GeliGasDatenabrufCommand::IssueMasterData {
        document: document.into(),
        sender: MarktpartnerCode::new(sender),
        receiver: MarktpartnerCode::new(receiver),
        point,
        message: body.message,
    };
    let fv = latest_format_version();
    let output = GeliGasDatenabrufWorkflow::handle(&Default::default(), command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &output.outbox)?;
    let due = mako_fristen::antwort::FristShape::EndOfWerktag(
        mako_fristen::antwort::GESCHAEFTSDATENANFRAGE_WERKTAGE,
    )
    .due_at(
        time::OffsetDateTime::now_utc(),
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let process_id = spawn_process::<GeliGasDatenabrufWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, fv),
        command,
        &[(ANTWORT_WINDOW_LABEL, due)],
        &[&key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Match the assignment writer against its own 44001 and the GNB's committed 44002.
#[must_use = "retain the verified assignment origin"]
pub(super) async fn confirmed_assignment_origin(
    state: &CommandsApiState,
    writer: ProcessId,
    parent: &str,
    nb: &str,
    assignment: &mako_markt::repository::LfZuordnung,
) -> Result<Option<ProcessId>, DispatchError> {
    use mako_engine::{event_store::EventStore as _, ids::StreamId};
    use mako_geli_gas::lieferbeginn::{GasProcessVariant, GasSupplierChangeEvent};
    let history = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &writer))
        .await?;
    let Some(opening) = history
        .first()
        .filter(|e| e.workflow_id.name.as_ref() == mako_geli_gas::WORKFLOW_NAME)
    else {
        return Ok(None);
    };
    let decode = |e: &mako_engine::envelope::EventEnvelope| {
        e.decode::<GasSupplierChangeEvent>()
            .map_err(|e| mako_engine::error::EngineError::Deserialization(e.to_string()))
    };
    let GasSupplierChangeEvent::Initiated {
        variant: GasProcessVariant::LieferbeginnGas,
        sender,
        receiver,
        malo_id,
        process_date,
        pruefidentifikator,
        ..
    } = decode(opening)?
    else {
        return Ok(None);
    };
    if pruefidentifikator.as_u32() != 44_001
        || sender.as_str() != assignment.lf_mp_id
        || receiver.as_str() != nb
        || malo_id.as_str() != parent
        || assignment.tranche_id.is_some()
        || !super::eog_stammdaten::stichtag(&process_date)
            .is_ok_and(|d| Some(d) == assignment.zuordnungsbeginn)
    {
        return Ok(None);
    }
    let Some(answer) = history
        .iter()
        .find(|e| e.event_type.as_ref() == "GasSupplierChangeAntwortGesendet")
    else {
        return Ok(None);
    };
    Ok(matches!(decode(answer)?, GasSupplierChangeEvent::AntwortGesendet { accepted: true, pid: 44_002, response_pid: Some(pid), .. } if pid.as_u32() == 44_002).then_some(writer))
}
