//! WiM Strom command wrappers and dispatchers.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use mako_fristen::antwort::Messtechnik;
use mako_wim::{StoerungsmeldungCommand, WimInsrptWorkflow};

use super::*;

pub(super) fn cmd_wim_geraetewechsel_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_geraetewechsel_beauftragen(s, p))
}

pub(super) fn cmd_wim_geraetewechsel_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_antwort(s, p, true))
}

pub(super) fn cmd_wim_geraetewechsel_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_antwort(s, p, false))
}

pub(super) fn cmd_wim_geraetewechsel_aperak<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    // A missing polarity is not an Anerkennung. The APERAK says whether the
    // message could be processed (`BGM+312` Anerkennung, `BGM+313` Fehler), and
    // defaulting the flag would put an Anerkennung on the wire for a caller that
    // never stated one — a binding statement to the counterparty, made by
    // omission. The field is required, the way `netzbilanzd` requires the
    // Prüfmitteilung's.
    let Some(positive) = p
        .get("positiv")
        .or_else(|| p.get("positive"))
        .and_then(serde_json::Value::as_bool)
    else {
        return Box::pin(std::future::ready(Err(DispatchError::InvalidPayload(
            "an APERAK must state its polarity — \"positiv\": true is the \
             Anerkennung (BGM+312), false the Fehlermeldung (BGM+313)"
                .to_owned(),
        ))));
    };
    Box::pin(dispatch_wim_aperak(s, p, positive))
}

pub(super) fn cmd_wim_gesamtvorgang_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_gesamtvorgang(s, p))
}

pub(super) fn cmd_wim_zuordnung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_zuordnung(s, p, true))
}

pub(super) fn cmd_wim_zuordnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_zuordnung(s, p, false))
}

pub(super) fn cmd_wim_weiterverpflichtung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_weiterverpflichtung_beantworten(s, p))
}

pub(super) fn cmd_wim_stoerung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_stoerung_antwort(s, p, true))
}

pub(super) fn cmd_wim_stoerung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_stoerung_antwort(s, p, false))
}

pub(super) fn cmd_wim_stoerung_ergebnis_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_stoerung_ergebnisbericht(s, p))
}

pub(super) fn cmd_wim_preisanfrage_angebot_senden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_preisanfrage_angebot_senden(s, p))
}

pub(super) fn cmd_wim_steuerungsauftrag_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_steuerungsauftrag_endantwort(s, p, true))
}

pub(super) fn cmd_wim_steuerungsauftrag_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_steuerungsauftrag_endantwort(s, p, false))
}

pub(super) fn cmd_wim_rechnung_annehmen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        let invoice_ref = extract_invoice_ref(p)?;
        let message_ref = remadv_message_ref(p);
        dispatch_to_process::<WimInvoicWorkflow, _>(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "wim-invoic",
            || InvoicCommand::SettleInvoice {
                message_ref: message_ref.clone(),
            },
        )
        .await
    })
}

pub(super) fn cmd_wim_rechnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        let invoice_ref = extract_invoice_ref(p)?;
        let reason = p
            .get("ablehnungsgrund")
            .and_then(|v| v.as_str())
            .unwrap_or("Automatisch ermittelte Abweichung — WiM 31009")
            .to_owned();
        // `SG7 AJT` is Muss on a Nicht-Zahlungsavis, and the tree it names
        // depends on who received the invoice: 31009 is `E_0264` toward an ESA,
        // `E_0566` toward an NB and `E_0210` toward an LF. `invoicd` resolves
        // all three and puts them in the payload.
        let message_ref = remadv_message_ref(p);
        let antwort = remadv_antwort(p);
        dispatch_to_process::<WimInvoicWorkflow, _>(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "wim-invoic",
            || InvoicCommand::DisputeInvoice {
                message_ref: message_ref.clone(),
                reason: reason.clone(),
                antwort: antwort.clone(),
            },
        )
        .await
    })
}

/// Spawn an outbound WiM MSB-Wechsel order (UTILMD 55039/55042/55051/55168).
///
/// **Roles: NB or MSB** — the PID decides the direction:
///
/// | PID   | Process                              | Von  | An   | Antwortfrist |
/// |-------|--------------------------------------|------|------|--------------|
/// | 55039 | Kündigung MSB                        | MSBN | MSBA | 3 WT |
/// | 55042 | Anmeldung MSB                        | MSBN | NB   | 5 WT |
/// | 55051 | Ende MSB (Abmeldung)                 | MSBA | NB   | 7 WT |
/// | 55168 | Verpflichtungsanfrage / Aufforderung | NB   | gMSB | 1 WT |
///
/// The caller supplies `melo_id`, `process_date`, and the counterparty MP-ID
/// (`receiver_mp_id`). Business key = `melo_id`.
///
/// Deadline: 5 Werktage for the counterparty's answer (WiM BK6-24-174).
pub(super) async fn dispatch_wim_geraetewechsel_beauftragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;

    let pid_code = payload
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .map(|n| n as u32)
        .unwrap_or(55_042);

    if !mako_wim::DEVICE_CHANGE_PIDS.contains(&pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "unsupported WiM MSB-Wechsel PID {pid_code}; expected one of {:?}",
            mako_wim::DEVICE_CHANGE_PIDS
        )));
    }

    let process_date = payload
        .get("process_date")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"process_date\" (YYYYMMDD in German local time)".to_owned(),
            )
        })?
        .to_owned();

    // The counterparty MP-ID cannot be derived from the MeLo alone: for 55039/55042
    // it is the NB, for 55051/55168 it is the nMSB. The ERP knows which.
    let receiver_mp_id = payload
        .get("receiver_mp_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"receiver_mp_id\" (Marktpartner-ID of the counterparty: \
                 the MSBA for 55039, the NB for 55042 and 55051, the gMSB for 55168)"
                    .to_owned(),
            )
        })?
        .to_owned();

    let pid = Pruefidentifikator::new(pid_code).map_err(DispatchError::InvalidPayload)?;
    let message_ref = MessageRef::new(uuid::Uuid::new_v4().simple().to_string());

    let sender = state.own_mp_id(
        &[match (pid_code / 1000, pid_code % 1000) {
            (55, 168) => "NB",
            (44, 168) => "GNB",
            (55, _) => "MSB",
            _ => "GMSB",
        }],
        "",
    )?;
    let order_key = crate::orchestrator::market_reference::msb_order_request(
        pid_code,
        &sender,
        &receiver_mp_id,
        message_ref.as_str(),
    );
    let keys = [melo_id.as_str(), order_key.as_str()];
    let domain_cmd = DeviceChangeCommand::InitiateDeviceChange {
        pid,
        sender: MarktpartnerCode::new(sender),
        receiver: MarktpartnerCode::new(receiver_mp_id),
        melo_id: melo_id.clone(),
        process_date,
        message_ref,
    };

    // Duplicate guard — a meter can be changed more than once, so only a
    // device change still in flight blocks. See `find_occupying_process`.
    let occupancy = find_occupying_process::<WimDeviceChangeWorkflow>(
        state,
        melo_id.as_str(),
        mako_wim::WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            melo_id = %melo_id,
            process_id = %dup_id,
            pid = pid_code,
            "wim.geraetewechsel.beauftragen refused: active device-change process already exists",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: melo_id.into(),
        });
    }

    let workflow_id = WorkflowId::new(mako_wim::WORKFLOW_NAME, latest_format_version());

    // Antwortfrist per process — NOT a flat 5 WT (BK6-24-174 WiM Teil 1):
    // 55039 → 3 WT · 55042 → 5 WT · 55051 → 7 WT · 55168 → 1 WT.
    let frist_wt = mako_wim::antwort_frist_werktage(pid_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!("no Antwortfrist defined for PID {pid_code}"))
    })?;
    let due_at = mako_fristen::deadline_at_werktage(
        time::OffsetDateTime::now_utc(),
        frist_wt,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let process_id = spawn_process::<WimDeviceChangeWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(mako_wim::AUFTRAG_ANTWORT_WINDOW_LABEL, due_at)],
        &keys,
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Dispatch the **business** Bestätigung or Ablehnung on a WiM MSB-Wechsel
/// process, looked up by `melo_id`.
///
/// Called for `wim.geraetewechsel.bestaetigen` and `wim.geraetewechsel.ablehnen`.
///
/// | Payload field | Required | Meaning |
/// |---|---|---|
/// | `melo_id` | yes | Business key of the process being answered |
/// | `antwortcode` | on Ablehnung | `SG4 STS+E01` DE 9013, from the process's EBD |
/// | `bemerkung` | no | `FTX+ACB` free text |
/// | `abweichender_termin` | with `Z01`/`Z12`/`Z14` | The date the answer confirms |
///
/// The **technical** APERAK is a separate command on a separate clock
/// (`wim.geraetewechsel.aperak`, 45 minutes): it says the message could be
/// processed and decides nothing.
///
/// On a Bestätigung the Antwortcode defaults to the tree's unconditional
/// Zustimmung (`E15` for the three UTILMD trees, `Z13` for the ORDRSP ones); an
/// Ablehnung has no defensible default and must name its ground.
pub(super) async fn dispatch_wim_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    bestaetigt: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;

    // `antwortcode` is the field name every other answering command in this
    // API uses; `reason` stays accepted as the Bemerkung because processd and
    // the ERP already send it.
    let antwortcode = payload
        .get("antwortcode")
        .or_else(|| payload.get("antwort_code"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let bemerkung = payload
        .get("bemerkung")
        .or_else(|| payload.get("reason"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let abweichender_termin = payload
        .get("abweichender_termin")
        .and_then(|v| v.as_str())
        .map(normalise_process_date);

    if !bestaetigt && antwortcode.is_none() {
        return Err(DispatchError::InvalidPayload(
            "an Ablehnung requires an antwortcode from the applicable Entscheidungsbaum".to_owned(),
        ));
    }

    // The default Zustimmung depends on which process is being answered, and
    // only the process knows its PID — so resolve it inside the closure
    // against the loaded state rather than guessing here.
    let identity =
        supplier_decision_identity(state, melo_id.as_str(), mako_wim::WORKFLOW_NAME, payload)
            .await?;
    let outcome = dispatch_to_identity_in_version::<WimDeviceChangeWorkflow, _>(
        state,
        identity,
        move |st, version| {
            let code = match antwortcode.clone() {
                Some(c) => c,
                None => default_zustimmung_for(st.offen()).ok_or_else(|| {
                    DispatchError::InvalidPayload("the process owes no answer".into())
                })?,
            };
            let assignment = matches!(
                st.offen(),
                mako_wim::DeviceChangeState::ValidationPassed(d)
                    | mako_wim::DeviceChangeState::AperakSent(d)
                    if matches!(d.pruefidentifikator.as_u32(), 55168 | 44168)
            );
            let command = if bestaetigt && assignment {
                if abweichender_termin.is_some() {
                    return Err(DispatchError::InvalidPayload(
                        "the gMSB confirms the NB’s assignment date".into(),
                    ));
                }
                let master = payload.get("stammdaten").ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "the gMSB confirmation requires stammdaten for the assigned Messlokation"
                            .into(),
                    )
                })?;
                let master_data = mako_service::json::from_value(master.clone())
                    .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
                DeviceChangeCommand::ConfirmGmsbAssignment {
                    answer_code: code,
                    note: bemerkung.clone(),
                    master_data,
                }
            } else {
                DeviceChangeCommand::DispatchAntwort {
                    bestaetigt,
                    antwort_code: code,
                    bemerkung: bemerkung.clone(),
                    abweichender_termin: abweichender_termin.clone(),
                }
            };
            if assignment {
                use mako_engine::workflow::Workflow as _;
                let output = WimDeviceChangeWorkflow::handle(st, command.clone())
                    .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
                super::eog_stammdaten::refuse_what_the_gate_refuses(
                    state,
                    version,
                    &output.outbox,
                )?;
            }
            Ok(command)
        },
    )
    .await?;
    if bestaetigt {
        record_informationsempfaenger(state, melo_id.as_str()).await;
    }
    Ok(outcome)
}

/// After a confirmed Beginn Messstellenbetrieb (55042 / 44042), record whom a
/// 21013 informs beside the MSBN: the MSBA (WiM Teil 1 Kap. 2.3.2 Nr. 17) and
/// the LF (Nr. 18), as marktd holds them on the confirmed Zuordnungsbeginn.
///
/// Best effort by design: the Bestätigung is already sent, and a party not
/// recorded here is escalated by name when the 21013 falls due, not dropped.
async fn record_informationsempfaenger(state: &CommandsApiState, melo_id: &str) {
    use mako_wim::DeviceChangeState as S;
    let Ok(S::AntwortGesendet(data)) =
        current_state::<WimDeviceChangeWorkflow>(state, melo_id, mako_wim::WORKFLOW_NAME).await
    else {
        return;
    };
    if !matches!(data.pruefidentifikator.as_u32(), 55_042 | 44_042) {
        return;
    }
    let Some(stichtag) = data
        .bestaetigter_zuordnungsbeginn
        .as_deref()
        .and_then(parse_yyyymmdd)
    else {
        return;
    };
    let empfaenger =
        informationsempfaenger(state.marktd_client.as_deref(), melo_id, stichtag).await;
    if let Err(e) = dispatch_to_process::<WimDeviceChangeWorkflow, _>(
        state,
        melo_id,
        mako_wim::WORKFLOW_NAME,
        || DeviceChangeCommand::RecordInformationsempfaenger { empfaenger },
    )
    .await
    {
        tracing::error!(
            melo_id,
            error = ?e,
            "the MSBA and LF of a confirmed MSB-Wechsel were not recorded — a 21013 escalates both"
        );
    }
}

/// The MSBA and the LF a 21013 informs (WiM Teil 1 Kap. 2.3.2 Nr. 17 / 18):
/// the MSB marktd assigns the Messlokation on `stichtag`, and the LF of the
/// one Marktlokation marktd links it to that day. Each is `None` — and logged
/// with why — when marktd cannot name it.
pub(super) async fn informationsempfaenger(
    marktd: Option<&mako_markt::marktd_client::MarktdClient>,
    melo_id: &str,
    stichtag: time::Date,
) -> mako_wim::geraetewechsel::Informationsempfaenger {
    use mako_markt::domain::Lokationstyp;
    let mut empfaenger = mako_wim::geraetewechsel::Informationsempfaenger::default();
    let Some(marktd) = marktd else {
        tracing::warn!(
            melo_id,
            "no [marktd] client — the MSBA and LF of a 21013 are unresolved"
        );
        return empfaenger;
    };
    match marktd.get_melo_msb_at(melo_id, stichtag).await {
        Ok(Some(msba)) => empfaenger.msba = Some(MarktpartnerCode::new(msba)),
        Ok(None) => {
            tracing::warn!(melo_id, %stichtag, "marktd assigns the Messlokation no MSB — no MSBA for a 21013")
        }
        Err(e) => tracing::warn!(melo_id, error = %e, "marktd: the MSBA of a 21013 is unresolved"),
    }
    let tag = stichtag.to_string();
    let malos: Vec<String> = match marktd.get_lokationen(melo_id, "melo", Some(&tag)).await {
        Ok(edges) => {
            let mut m: Vec<String> = edges
                .into_iter()
                .filter_map(|e| match (e.von_typ, e.nach_typ) {
                    (Lokationstyp::Malo, Lokationstyp::Melo) if e.nach_id == melo_id => {
                        Some(e.von_id)
                    }
                    (Lokationstyp::Melo, Lokationstyp::Malo) if e.von_id == melo_id => {
                        Some(e.nach_id)
                    }
                    _ => None,
                })
                .collect();
            m.sort();
            m.dedup();
            m
        }
        Err(e) => {
            tracing::warn!(melo_id, error = %e, "marktd: the Marktlokation of a 21013 is unresolved");
            return empfaenger;
        }
    };
    let [malo] = malos.as_slice() else {
        tracing::warn!(
            melo_id,
            ?malos,
            "marktd links the Messlokation to no single Marktlokation — no LF for a 21013"
        );
        return empfaenger;
    };
    match marktd.get_versorgung(malo).await {
        Ok(Some(v)) => {
            empfaenger.lf = v
                .single_assignment_on(stichtag)
                .map(|z| MarktpartnerCode::new(z.lf_mp_id.as_str()))
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(malo, error = %e, "marktd: the LF of a 21013 is unresolved"),
    }
    if empfaenger.lf.is_none() {
        tracing::warn!(
            malo,
            "marktd names no LF of the Marktlokation — a 21013 escalates it"
        );
    }
    empfaenger
}

/// `YYYYMMDD` → a date.
pub(super) fn parse_yyyymmdd(raw: &str) -> Option<time::Date> {
    let format = match raw.len() {
        8 => time::macros::format_description!("[year][month][day]"),
        10 => time::macros::format_description!("[year]-[month]-[day]"),
        _ => return None,
    };
    time::Date::parse(raw, format).ok()
}

/// The unconditional Zustimmung code for whichever MSB-Wechsel process this
/// stream is running.
fn default_zustimmung_for(state: &mako_wim::DeviceChangeState) -> Option<String> {
    use mako_wim::DeviceChangeState as S;
    let data = match state {
        S::ValidationPassed(d) | S::AperakSent(d) => d,
        _ => return None,
    };
    let ebd = mako_wim::geraetewechsel::wim_ebd(data.pruefidentifikator.as_u32())?;
    // Named on the tree rather than inferred: `E_0202` publishes both `E15`
    // and `Z01` as Muss with no Bedingung, and picking `Z01` for a plain
    // acceptance asserts a Terminänderung that did not happen.
    let code = match ebd {
        mako_pruefung::codes::EBD_WEITERVERPFLICHTUNG => "Z13",
        _ => "E15",
    };
    mako_pruefung::codes::lookup(ebd, code).map(|c| c.code.to_owned())
}

/// `YYYY-MM-DD` or `YYYYMMDD` in, `YYYYMMDD` out.
fn normalise_process_date(raw: &str) -> String {
    raw.chars().filter(char::is_ascii_digit).collect()
}

/// Report the outcome of the Gesamtvorgang as the **MSBN**
/// (`wim.gesamtvorgang.melden`, IFTSTA 21010 / 21009).
///
/// | Payload field | Required | Meaning |
/// |---|---|---|
/// | `melo_id` | yes | Business key of the Beginn-Messstellenbetrieb process |
/// | `erfolgreich` | no (default `true`) | 21010 vs. 21009 |
/// | `zuordnungsbeginn` | on success | `SG15 DTM+2380`, the day the MSBN takes over |
///
/// The date must lie inside the ±9-Werktage Realisierungskorridor around the
/// Zuordnungsbeginn the NB confirmed; the workflow refuses one that does not.
pub(super) async fn dispatch_wim_gesamtvorgang(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;
    // The outcome is the message, so it is stated rather than defaulted: a
    // Gesamtvorgang reported successful by omission tells the NB to assign the
    // MSBN.
    let Some(erfolgreich) = payload
        .get("erfolgreich")
        .and_then(serde_json::Value::as_bool)
    else {
        return Err(DispatchError::InvalidPayload(
            "a Mitteilung über den Gesamtvorgang must state \"erfolgreich\" \
             (WiM Teil 1 Kap. 2.3.2 Nr. 7)"
                .to_owned(),
        ));
    };
    let zuordnungsbeginn = payload
        .get("zuordnungsbeginn")
        .and_then(|v| v.as_str())
        .map(normalise_process_date);
    if erfolgreich && zuordnungsbeginn.is_none() {
        return Err(DispatchError::InvalidPayload(
            "an erfolgreicher Gesamtvorgang must carry \"zuordnungsbeginn\" — the NB assigns \
             the MSBN from that day, 00:00 Uhr (WiM Teil 1 Kap. 2.1.1)"
                .to_owned(),
        ));
    }
    let document_id = uuid::Uuid::new_v4().simple().to_string();
    dispatch_to_process::<WimDeviceChangeWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::WORKFLOW_NAME,
        move || DeviceChangeCommand::MeldeGesamtvorgang {
            document_id: document_id.clone(),
            erfolgreich,
            zuordnungsbeginn: zuordnungsbeginn.clone(),
        },
    )
    .await
}

/// Decide the Zuordnung as the **NB** (IFTSTA 21012 / 21011).
///
/// This is the constitutive step: on `zugeordnet` the MSBN is assigned from the
/// date it reported and the MSBA's assignment ends at the same instant.
pub(super) async fn dispatch_wim_zuordnung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    zugeordnet: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;
    dispatch_to_process::<WimDeviceChangeWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::WORKFLOW_NAME,
        move || DeviceChangeCommand::DispatchZuordnung { zugeordnet },
    )
    .await
}

/// Dispatch the technical APERAK on a WiM MSB-Wechsel process.
///
/// Separate from [`dispatch_wim_antwort`] on purpose: two messages, two
/// Fristen (45 min vs. 3/5/7/1 Werktage), two decisions.
pub(super) async fn dispatch_wim_aperak(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;

    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    // WiM uses melo_id as the business key (not malo_id).
    dispatch_to_process::<WimDeviceChangeWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::WORKFLOW_NAME,
        move || DeviceChangeCommand::DispatchAperak {
            positive,
            reason: reason.clone(),
        },
    )
    .await
}

/// Dispatch the MSBA's ORDRSP answer to an inbound Weiterverpflichtungsauftrag
/// (ORDERS 17002).
///
/// | Payload field | Required | Meaning |
/// |---|---|---|
/// | `melo_id` | yes | Business key of the process being answered |
/// | `bestaetigtes_zuordnungsende` | for the cap check | The Zuordnungsende the NB confirmed on the Abmeldung |
/// | `abmeldegrund` | for the cap check | `anschlussnutzerwechsel` (3 Monate) · `vertragsende` · `ausserbetriebnahme` (1 Monat) |
/// | `bereits_ausgeschoepft` | no | `true` on a *further* order after the maximum was reached |
/// | `antwortcode` | when the cap check cannot run | `Z13` · `Z14` · `Z22` from the Sparte's tree |
/// | `abweichender_termin` | with `Z14`/`Z22` | The corrected date the answer names |
///
/// The Antwortcode is a computation, not a choice:
/// [`mako_pruefung::msb::pruefe_weiterverpflichtung`] measures the requested
/// date against „längstens drei Monate" resp. „längstens einen Monat" from the
/// confirmed Zuordnungsende (WiM Teil 1 Kap. 2.4.2 Nr. 4). `Z13` asserts the
/// request is inside that cap, so the command refuses to answer without either
/// the cap inputs or an explicit code.
pub(super) async fn dispatch_wim_weiterverpflichtung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;
    let explicit = payload
        .get("antwortcode")
        .or_else(|| payload.get("antwort_code"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let explicit_termin = payload
        .get("abweichender_termin")
        .and_then(|v| v.as_str())
        .map(normalise_process_date);
    let bestaetigtes_ende = payload
        .get("bestaetigtes_zuordnungsende")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let grund = abmeldegrund_from(payload)?;
    let bereits_ausgeschoepft = payload
        .get("bereits_ausgeschoepft")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    dispatch_to_process_with_state::<mako_wim::WimWeiterverpflichtungWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::weiterverpflichtung::WORKFLOW_NAME,
        move |st| {
            let mako_wim::weiterverpflichtung::WeiterverpflichtungState::AuftragEmpfangen(data) =
                st
            else {
                return Err(DispatchError::InvalidPayload(format!(
                    "the Weiterverpflichtung process is in state {} and owes no answer",
                    st.label()
                )));
            };
            match (bestaetigtes_ende.as_deref(), grund) {
                (Some(ende), Some(grund)) => {
                    let auftrag = mako_pruefung::msb::types::WeiterverpflichtungAuftrag {
                        melo_id: data.melo_id.as_str().to_owned(),
                        bestaetigtes_zuordnungsende: parse_process_date(ende)?,
                        verschobenes_zuordnungsende: parse_process_date(
                            &data.verschobenes_zuordnungsende,
                        )?,
                        sparte: match data.sparte {
                            mako_engine::types::Sparte::Gas => {
                                mako_pruefung::msb::types::Sparte::Gas
                            }
                            mako_engine::types::Sparte::Strom => {
                                mako_pruefung::msb::types::Sparte::Strom
                            }
                        },
                        grund,
                        bereits_ausgeschoepft,
                    };
                    let entscheidung = mako_pruefung::msb::pruefe_weiterverpflichtung(&auftrag);
                    let (code, termin) = weiterverpflichtung_antwort(&entscheidung);
                    Ok(
                        mako_wim::weiterverpflichtung::WeiterverpflichtungCommand::DispatchAntwort {
                            antwort_code: code,
                            abweichender_termin: termin,
                        },
                    )
                }
                _ => {
                    let code = explicit.clone().ok_or_else(|| {
                        DispatchError::InvalidPayload(
                            "supply \"bestaetigtes_zuordnungsende\" and \"abmeldegrund\" so the \
                             Weiterverpflichtungszeitraum can be measured, or name the \
                             \"antwortcode\" (Z13 / Z14 / Z22) explicitly — Z13 is a claim that \
                             the request is inside the cap"
                                .to_owned(),
                        )
                    })?;
                    Ok(
                        mako_wim::weiterverpflichtung::WeiterverpflichtungCommand::DispatchAntwort {
                            antwort_code: code,
                            abweichender_termin: explicit_termin.clone(),
                        },
                    )
                }
            }
        },
    )
    .await
}

/// The Antwortcode and the corrected date a Weiterverpflichtung decision names.
fn weiterverpflichtung_antwort(
    entscheidung: &mako_pruefung::MsbEntscheidung,
) -> (String, Option<String>) {
    let antwort = match entscheidung {
        mako_pruefung::MsbEntscheidung::Accept(d) => Some(d),
        mako_pruefung::MsbEntscheidung::Reject(r) => Some(&r.antwort),
        // The cap is arithmetic on two dates that are both present here, so the
        // tree has no Klärfall to escalate into.
        mako_pruefung::MsbEntscheidung::Escalate { .. } => None,
    };
    antwort.map_or_else(
        || ("Z14".to_owned(), None),
        |a| {
            (
                a.antwortcode.clone(),
                a.abweichender_termin
                    .map(|d| format!("{:04}{:02}{:02}", d.year(), u8::from(d.month()), d.day())),
            )
        },
    )
}

/// Read the Abmeldegrund of the Ende Messstellenbetrieb this Weiterverpflichtung
/// follows — it is what caps the period at three months or one.
fn abmeldegrund_from(
    payload: &serde_json::Value,
) -> Result<Option<mako_pruefung::msb::types::Abmeldegrund>, DispatchError> {
    use mako_pruefung::msb::types::Abmeldegrund;
    match payload.get("abmeldegrund").and_then(|v| v.as_str()) {
        None => Ok(None),
        Some("anschlussnutzerwechsel") => Ok(Some(Abmeldegrund::AnschlussnutzerWechsel)),
        Some("vertragsende") => Ok(Some(Abmeldegrund::VertragsEnde)),
        Some("ausserbetriebnahme") => Ok(Some(Abmeldegrund::Ausserbetriebnahme)),
        Some(other) => Err(DispatchError::InvalidPayload(format!(
            "\"abmeldegrund\" must be one of anschlussnutzerwechsel, vertragsende, \
             ausserbetriebnahme; got {other:?}"
        ))),
    }
}

/// `YYYY-MM-DD` or `YYYYMMDD` in, a `Date` out.
fn parse_process_date(raw: &str) -> Result<time::Date, DispatchError> {
    let compact = normalise_process_date(raw);
    let bytes = compact.as_bytes();
    if bytes.len() != 8 {
        return Err(DispatchError::InvalidPayload(format!(
            "expected a date as YYYY-MM-DD or YYYYMMDD, got {raw:?}"
        )));
    }
    let num = |from: usize, to: usize| compact[from..to].parse::<u32>().ok();
    let (Some(y), Some(m), Some(d)) = (num(0, 4), num(4, 6), num(6, 8)) else {
        return Err(DispatchError::InvalidPayload(format!(
            "expected a date as YYYY-MM-DD or YYYYMMDD, got {raw:?}"
        )));
    };
    let month = u8::try_from(m)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .ok_or_else(|| DispatchError::InvalidPayload(format!("{raw:?} names no month")))?;
    i32::try_from(y)
        .ok()
        .and_then(|y| u8::try_from(d).ok().map(|d| (y, d)))
        .and_then(|(y, d)| time::Date::from_calendar_date(y, month, d).ok())
        .ok_or_else(|| DispatchError::InvalidPayload(format!("{raw:?} is not a calendar date")))
}

/// Dispatch the MSB's answer to an inbound INSRPT Störungsmeldung.
///
/// `messtechnik` is the caller's, because it is the MSB's own device registry
/// that knows it and it is what sizes the Ergebnisfrist the Bestätigung opens
/// (WiM Strom Teil 2 Kap. 1.2 Nr. 7). Absent, the fastest branch applies: a
/// window that closes early is visible, one that closes late is not.
pub(super) async fn dispatch_wim_stoerung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    bestaetigung: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;
    let status_code = payload
        .get("status_code")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let messtechnik = messtechnik_from(payload)?;
    let pid = Pruefidentifikator::new(if bestaetigung { 23_004 } else { 23_003 })
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    dispatch_to_process::<WimInsrptWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::insrpt::WORKFLOW_NAME,
        move || StoerungsmeldungCommand::DispatchAntwort {
            pid,
            status_code,
            message_ref: MessageRef::new(format!("WIM-INSRPT-{}", uuid::Uuid::new_v4())),
            sent_at: time::OffsetDateTime::now_utc(),
            messtechnik,
        },
    )
    .await
}

/// Dispatch the MSB's INSRPT 23008 Ergebnisbericht, which closes the Use-Case.
pub(super) async fn dispatch_wim_stoerung_ergebnisbericht(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let melo_id = extract_melo_id(payload)?;
    let status_code = payload
        .get("status_code")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    dispatch_to_process::<WimInsrptWorkflow, _>(
        state,
        melo_id.as_str(),
        mako_wim::insrpt::WORKFLOW_NAME,
        move || StoerungsmeldungCommand::DispatchErgebnisbericht {
            message_ref: MessageRef::new(format!("WIM-INSRPT-{}", uuid::Uuid::new_v4())),
            status_code,
        },
    )
    .await
}

/// Read the Messtechnik at the Messlokation from the payload.
///
/// Accepted values are the three WiM Teil 2 branches; anything else is refused
/// rather than defaulted, because guessing picks a Frist.
fn messtechnik_from(payload: &serde_json::Value) -> Result<Messtechnik, DispatchError> {
    match payload.get("messtechnik").and_then(|v| v.as_str()) {
        None | Some("rlm-oder-ims-ms-hs") => Ok(Messtechnik::RlmOderImsMsHs),
        Some("kme-ohne-rlm") => Ok(Messtechnik::KmeOhneRlm),
        Some("rlm-oder-ims-ns") => Ok(Messtechnik::RlmOderImsNs),
        Some(other) => Err(DispatchError::InvalidPayload(format!(
            "\"messtechnik\" must be one of kme-ohne-rlm, rlm-oder-ims-ns, \
             rlm-oder-ims-ms-hs; got {other:?}"
        ))),
    }
}

/// Dispatch `PreisanfrageCommand::SendAngebot` to the `wim-preisanfrage`
/// process the inbound REQOTE opened, keyed on the location it addressed.
///
/// The workflow queues the QUOTES under the PID that answers the stored REQOTE
/// PID (35001 → 15001, …) and echoes the location, which is what the
/// requester resumes its process by.
///
/// | Payload field | Required | Meaning |
/// |---|---|---|
/// | `melo_id` or `malo_id` | one of them | The REQOTE's `LOC+172` |
pub(super) async fn dispatch_wim_preisanfrage_angebot_senden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let location = extract_location(payload)?;
    let equipment_key = format!("wim-equipment-offer:{location}");
    let registry = state.store.as_process_registry();
    let mut candidates = registry
        .lookup_correlated(state.tenant_id, &equipment_key)
        .await?;
    candidates.extend(
        registry
            .lookup_correlated(state.tenant_id, &location)
            .await?,
    );
    let id: Option<mako_engine::ids::ProcessId> = payload
        .get("process_id")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let mut eligible = Vec::new();
    for candidate in candidates.into_iter().filter(|c| {
        c.workflow_id.name.as_ref() == mako_wim::PREISANFRAGE_WORKFLOW_NAME
            && id.is_none_or(|id| c.process_id == id)
    }) {
        let process = mako_engine::process::Process::<WimPreisanfrageWorkflow, _>::from_identity(
            state.store.clone(),
            candidate.clone(),
        );
        if matches!(process.state().await?.offen(), mako_wim::preisanfrage::PreisanfrageState::ValidationPassed(d) if state.parties.is_own_mp_id(d.receiver.as_str()))
        {
            eligible.push(candidate);
        }
    }
    let identity = match eligible.len() {
        0 => {
            return Err(DispatchError::ProcessNotFound {
                business_key: location,
                workflow_name: mako_wim::PREISANFRAGE_WORKFLOW_NAME,
            });
        }
        1 => eligible.remove(0),
        count => {
            return Err(DispatchError::AmbiguousProcess {
                business_key: location,
                count,
            });
        }
    };
    dispatch_to_identity_in_version::<WimPreisanfrageWorkflow, _>(state, identity, move |_, _| {
        Ok(PreisanfrageCommand::SendAngebot {
            message_ref: MessageRef::new(format!("WIM-QUOTES-{}", uuid::Uuid::new_v4())),
            location,
        })
    })
    .await
}

/// The location a Preisanfrage addresses: a Messlokation (35001, 35005) or a
/// Marktlokation (35002, 35004), whichever the payload names.
fn extract_location(payload: &serde_json::Value) -> Result<String, DispatchError> {
    let named = |key: &str| payload.get(key).filter(|v| !v.is_null());
    match (named("melo_id"), named("malo_id")) {
        (Some(_), None) => Ok(extract_melo_id(payload)?.as_str().to_owned()),
        (None, Some(_)) => Ok(extract_malo_id(payload)?.as_str().to_owned()),
        (Some(_), Some(_)) => Err(DispatchError::InvalidPayload(
            "name the Preisanfrage's location once — \"melo_id\" or \"malo_id\", not both"
                .to_owned(),
        )),
        (None, None) => Err(DispatchError::InvalidPayload(
            "payload must name the location the REQOTE addresses — \"melo_id\" or \"malo_id\""
                .to_owned(),
        )),
    }
}

/// Body of `wim.preisanfrage.anfragen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreisanfrageBody {
    /// Required for the equipment takeover quotation.
    takeover: Option<mako_wim::preisanfrage::TakeoverRequest>,
    /// REQOTE Prüfidentifikator: 35001, 35002, 35004 or 35005.
    pid: u32,
    /// MP-ID of the MSB asked for the Angebot.
    empfaenger_mp_id: String,
    /// The Messlokation the Anfrage addresses.
    #[serde(default)]
    melo_id: Option<String>,
    /// The Marktlokation the Anfrage addresses.
    #[serde(default)]
    malo_id: Option<String>,
    /// `NB` or `LF` — the role asking a 35004/35005; needed when the
    /// deployment plays both.
    #[serde(default)]
    anfragender: Option<String>,
}

pub(super) fn cmd_wim_preisanfrage_anfragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_preisanfrage_anfragen(s, p))
}

/// Check the addressed gMSB, frozen assignment end, realisation corridor and incumbent on the actual MeLo.
pub(super) async fn check_commissioning_start(
    state: &CommandsApiState,
    parent: mako_engine::ids::ProcessId,
    request: &mako_wim::commissioning::EquipmentRequest,
) -> Result<(), DispatchError> {
    use mako_wim::commissioning::{WORKFLOW_NAME, WimCommissioningWorkflow};
    let candidates = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, request.melo.as_str())
        .await?;
    let identity = candidates
        .into_iter()
        .find(|id| id.process_id == parent)
        .ok_or_else(|| {
            DispatchError::InvalidPayload("the gMSB process does not own this Messlokation".into())
        })?;
    let duty = match identity.workflow_id.name.as_ref() {
        WORKFLOW_NAME => {
            mako_engine::process::Process::<WimCommissioningWorkflow, _>::from_identity(
                state.store.clone(),
                identity,
            )
            .state()
            .await?
        }
        mako_wim::WORKFLOW_NAME => {
            let current =
                mako_engine::process::Process::<WimDeviceChangeWorkflow, _>::from_identity(
                    state.store.clone(),
                    identity,
                )
                .state()
                .await?;
            let mako_wim::DeviceChangeState::GmsbCommissioning(duty) = current else {
                return Err(DispatchError::InvalidPayload(
                    "the gMSB has not confirmed self-assignment".into(),
                ));
            };
            duty
        }
        _ => {
            return Err(DispatchError::InvalidPayload(
                "unrelated gMSB commissioning process".into(),
            ));
        }
    };
    let source = duty.commitment().ok_or_else(|| {
        DispatchError::InvalidPayload("missing originating gMSB instruction".into())
    })?;
    source
        .check_start(request)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let day = source.assignment_end.previous_day().ok_or_else(|| {
        DispatchError::InvalidPayload("the assignment end lacks a previous day".into())
    })?;
    let client = state
        .marktd_client
        .as_ref()
        .ok_or_else(|| DispatchError::InvalidPayload("the incumbent MSB requires marktd".into()))?;
    let incumbent = client
        .get_melo_msb_at(request.melo.as_str(), day)
        .await
        .map_err(|e| {
            DispatchError::InvalidPayload(format!("lookup of incumbent MSB failed: {e}"))
        })?;
    if incumbent.as_deref() != Some(request.incumbent.as_str()) {
        return Err(DispatchError::InvalidPayload(
            "the equipment recipient must be the incumbent MSB before the recorded assignment end"
                .into(),
        ));
    }
    Ok(())
}

/// Send a REQOTE Preisanfrage and open the process the MSB's QUOTES resumes.
///
/// The process is keyed on the location the REQOTE carries in `LOC+172`, which
/// the answering QUOTES echoes and the ingest resumes by. The MSB's answer
/// window is registered in the same write, per PID from the table the
/// responding side sizes its own by ([`mako_wim::preisanfrage_antwort_frist_werktage`]):
/// 35001 4 WT, 35002 5 WT, 35005 5 WT; 35004 states none, so it carries none.
async fn dispatch_wim_preisanfrage_anfragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: PreisanfrageBody = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))?;
    if !mako_wim::REQOTE_PIDS.contains(&body.pid) {
        return Err(DispatchError::InvalidPayload(format!(
            "\"pid\" must be a Preisanfrage REQOTE PID (35001/35002/35004/35005); got {}",
            body.pid
        )));
    }
    let pid = Pruefidentifikator::new(body.pid).map_err(DispatchError::InvalidPayload)?;
    let receiver = body.empfaenger_mp_id.trim();
    if receiver.is_empty() {
        return Err(DispatchError::InvalidPayload(
            "\"empfaenger_mp_id\" must name the MSB asked for the Angebot".to_owned(),
        ));
    }
    let mut ids = serde_json::Map::new();
    if let Some(m) = &body.melo_id {
        ids.insert("melo_id".to_owned(), serde_json::Value::String(m.clone()));
    }
    if let Some(m) = &body.malo_id {
        ids.insert("malo_id".to_owned(), serde_json::Value::String(m.clone()));
    }
    let location = extract_location(&serde_json::Value::Object(ids))?;

    let occupancy = find_occupying_process::<WimPreisanfrageWorkflow>(
        state,
        &location,
        mako_wim::PREISANFRAGE_WORKFLOW_NAME,
    )
    .await?;
    if let Some(process_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id,
            malo_id: location,
        });
    }

    let deadlines: Vec<(&'static str, time::OffsetDateTime)> =
        mako_wim::preisanfrage_antwort_frist_werktage(body.pid)
            .map(|wt| {
                (
                    mako_wim::PREISANFRAGE_DEADLINE_LABEL,
                    mako_fristen::deadline_at_werktage(
                        time::OffsetDateTime::now_utc(),
                        wt,
                        mako_fristen::HolidayCalendar::BdewMaKo,
                    ),
                )
            })
            .into_iter()
            .collect();
    let document = format!("WRQ{}", uuid::Uuid::new_v4().simple());
    let equipment_role = match body.takeover.as_ref().map(|request| request.sector) {
        Some(mako_engine::types::Sparte::Gas) => "GMSB",
        _ => "MSB",
    };
    if let Some(takeover) = &body.takeover {
        let sector = match takeover.sector {
            mako_engine::types::Sparte::Strom => crate::party_registry::RoleSparte::Strom,
            mako_engine::types::Sparte::Gas => crate::party_registry::RoleSparte::Gas,
        };
        let own = state.own_mp_id(&[equipment_role], "anfragender")?;
        if state.parties.sparte_of(&own) != Some(sector) || body.melo_id.is_none() {
            return Err(DispatchError::InvalidPayload(
                "the 35001 needs the issuing MSB’s sector and a Messlokation".into(),
            ));
        }
        if let Some(parent) = takeover.commissioning_process_id {
            check_commissioning_start(
                state,
                parent,
                &mako_wim::commissioning::EquipmentRequest {
                    pid: body.pid,
                    document: MessageRef::new(document.as_str()),
                    gmsb: MarktpartnerCode::new(own.as_str()),
                    incumbent: MarktpartnerCode::new(receiver),
                    melo: MeLo::new(location.as_str()),
                    transfer_date: takeover.transfer_date,
                },
            )
            .await?;
        }
    }
    let command = PreisanfrageCommand::SendReqote {
        takeover: body.takeover,
        pid,
        sender: MarktpartnerCode::new(state.own_mp_id(
            &match (body.pid, body.anfragender.as_deref().map(str::trim)) {
                (35_001, _) => vec![equipment_role],
                (35_002, _) => vec!["LF"],
                (_, Some("NB")) => vec!["NB"],
                (_, Some("LF")) => vec!["LF"],
                (_, None) => vec!["NB", "LF"],
                (_, Some(other)) => {
                    return Err(DispatchError::InvalidPayload(format!(
                        "\"anfragender\" must be NB or LF; got {other:?}"
                    )));
                }
            },
            "anfragender",
        )?),
        receiver: MarktpartnerCode::new(receiver),
        location: location.clone(),
        message_ref: MessageRef::new(document),
    };
    if body.pid == 35001 {
        use mako_engine::workflow::Workflow as _;
        let out = WimPreisanfrageWorkflow::handle(&Default::default(), command.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }
    let process_id = spawn_process::<WimPreisanfrageWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(
            mako_wim::PREISANFRAGE_WORKFLOW_NAME,
            latest_format_version(),
        ),
        command,
        &deadlines,
        &[location.as_str()],
    )
    .await?;
    drop(occupancy);
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Dispatch `wim.steuerungsauftrag.bestaetigen` / `.ablehnen` to an existing
/// `WimSteuerungsauftragWorkflow` process looked up by `tx_id`.
///
/// The `tx_id` is the transaction ID that arrived in the original
/// `POST /steuerbefehl/konfiguration/` or `/initialZustand/` REST request.
/// It is the natural business key for the process registry.
pub(super) async fn dispatch_steuerungsauftrag_endantwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    positive: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let tx_id = payload
        .get("tx_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"tx_id\" (transaction ID from the original \
             konfiguration/initialZustand request)"
                    .into(),
            )
        })?
        .to_owned();

    let reason = payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    if positive {
        let reference_id = payload
            .get("reference_id")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        // ── Konfigurationsprodukt eligibility guard ───────────────────────────
        // Before dispatching the positive ORDRSP, verify that the SR has the
        // requested `produkt_code` in its contracted `konfigurationsprodukte`
        // list in `marktd`.  If the product is not contracted, auto-dispatch
        // `ablehnen` with ERC A99 instead of the requested `bestaetigen`.
        //
        // Only runs when:
        //   1. `state.marktd_client` is configured (optional — disabled in dev mode)
        //   2. The process state is `Received` with a `produkt_code` set
        //   3. The `location_id` is a SteuerbareRessource (SR ID starts with "C")
        if let Some(ref marktd) = state.marktd_client {
            use mako_wim::steuerungsauftrag::{LocationId, SteuerungsauftragState};
            // Look up the process identity for this tx_id.
            let registry = state.store.as_process_registry();
            if let Ok(identities) = registry.lookup_correlated(state.tenant_id, &tx_id).await {
                let maybe_identity = identities.into_iter().find(|id| {
                    id.workflow_id.name.as_ref() == mako_wim::steuerungsauftrag::WORKFLOW_NAME
                });

                if let Some(identity) = maybe_identity {
                    let proc =
                        mako_engine::process::Process::<
                            WimSteuerungsauftragWorkflow,
                            Arc<mako_engine::store_slatedb::SlateDbStore>,
                        >::from_identity(Arc::clone(&state.store), identity);

                    if let Ok(SteuerungsauftragState::Received(ref data)) =
                        proc.state_with_snapshot(&state.snapshot_store).await
                        && let (LocationId::Sr(sr_id), Some(produkt_code)) =
                            (&data.location_id, &data.produkt_code)
                    {
                        match marktd.get_konfigurationsprodukte(sr_id.as_ref()).await {
                            Ok(Some(products)) => {
                                let contracted = products.iter().any(|p| {
                                    // BO4E `Konfigurationsprodukt.produktcode`; the
                                    // camelCase/snake_case variants are legacy fallbacks.
                                    p.get("produktcode")
                                        .or_else(|| p.get("produktCode"))
                                        .or_else(|| p.get("produkt_code"))
                                        .and_then(|v| v.as_str())
                                        .map(|code| code == produkt_code.as_str())
                                        .unwrap_or(false)
                                });
                                if !contracted {
                                    let reject_reason = format!(
                                        "ERC A99: Konfigurationsprodukt '{}' is not in the \
                                         contracted konfigurationsprodukte list for SR {}",
                                        produkt_code, sr_id
                                    );
                                    tracing::warn!(
                                        tx_id = %tx_id,
                                        sr_id = %sr_id,
                                        produkt_code = %produkt_code,
                                        "M1: Konfigurationsprodukt not contracted — auto-dispatching ablehnen (ERC A99)"
                                    );
                                    return dispatch_to_process::<WimSteuerungsauftragWorkflow, _>(
                                        state,
                                        &tx_id,
                                        mako_wim::steuerungsauftrag::WORKFLOW_NAME,
                                        move || mako_wim::steuerungsauftrag::SteuerungsauftragCommand::SendEndantwortNegativ {
                                            reason: Some(reject_reason),
                                        },
                                    )
                                    .await;
                                }
                            }
                            Ok(None) => {
                                tracing::warn!(
                                    tx_id = %tx_id,
                                    sr_id = %sr_id,
                                    "M1: SR not found in marktd — skipping Konfigurationsprodukt guard"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    tx_id = %tx_id,
                                    sr_id = %sr_id,
                                    error = %e,
                                    "M1: marktd request failed — skipping Konfigurationsprodukt guard (fail-open)"
                                );
                            }
                        }
                    }
                }
            }
        }

        dispatch_to_process::<WimSteuerungsauftragWorkflow, _>(
            state,
            &tx_id,
            mako_wim::steuerungsauftrag::WORKFLOW_NAME,
            move || SteuerungsauftragCommand::SendEndantwortPositiv {
                reference_id: reference_id.clone(),
            },
        )
        .await
    } else {
        dispatch_to_process::<WimSteuerungsauftragWorkflow, _>(
            state,
            &tx_id,
            mako_wim::steuerungsauftrag::WORKFLOW_NAME,
            move || SteuerungsauftragCommand::SendEndantwortNegativ {
                reason: reason.clone(),
            },
        )
        .await
    }
}

// ── WiM Rechnungsabwicklung MSB über LF ──────────────────────────────────────

pub(super) fn cmd_wim_rechnungsabwicklung_beenden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_rechnungsabwicklung_beenden(s, p))
}

pub(super) fn cmd_wim_rechnungsabwicklung_zustimmen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_rechnungsabwicklung_antwort(s, p, true))
}

pub(super) fn cmd_wim_rechnungsabwicklung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_rechnungsabwicklung_antwort(s, p, false))
}

/// Spawn an outbound Beendigung Rechnungsabwicklung (ORDERS 17006).
///
/// Either side of the arrangement may end it (AWH Aktivitätsdiagramme WiM V1.3
/// Kap. 2.9/2.11), so the sending role is whatever this deployment is; the
/// counterparty MP-ID comes from the ERP, which knows whom the arrangement is
/// with. The counterparty answers with ORDRSP 19009/19010, which resumes this
/// process by MaLo.
pub(super) async fn dispatch_wim_rechnungsabwicklung_beenden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_wim::rechnungsabwicklung::BeendigungDurch;
    use mako_wim::{RechnungsabwicklungCommand, WimRechnungsabwicklungWorkflow};

    let malo_id = extract_malo_id(payload)?;
    let counterparty = payload
        .get("counterparty_mp_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"counterparty_mp_id\" (Marktpartner-ID of the \
                 other side of the arrangement — the MSB when the LF ends it, \
                 the LF when the MSB does)"
                    .to_owned(),
            )
        })?
        .to_owned();

    // This party ends the arrangement: an LF-only deployment as LF, an
    // MSB-only one as MSB, one playing both names its role.
    let rollen = &state.configured_marktrollen;
    let ist = |r: &str| rollen.iter().any(|x| x.eq_ignore_ascii_case(r));
    let beendet_durch = match payload.get("rolle").and_then(|v| v.as_str()) {
        Some(r) if r.eq_ignore_ascii_case("lf") => BeendigungDurch::Lf,
        Some(r) if r.eq_ignore_ascii_case("msb") => BeendigungDurch::Msb,
        Some(other) => {
            return Err(DispatchError::InvalidPayload(format!(
                "\"rolle\" must be LF or MSB, not {other:?}"
            )));
        }
        None if ist("LF") && !ist("MSB") => BeendigungDurch::Lf,
        None if ist("MSB") && !ist("LF") => BeendigungDurch::Msb,
        None => {
            return Err(DispatchError::InvalidPayload(
                "state \"rolle\" (LF or MSB) — the side that ends the Rechnungsabwicklung \
                 decides whether the 17006 carries its Grund der Anforderung"
                    .to_owned(),
            ));
        }
    };
    // `DTM+203` is Muss (ORDERS AHB 1.1b Kap. 4.14.2, S. 93).
    let ausfuehrungsdatum = payload
        .get("ausfuehrungsdatum")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(normalise_process_date)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"ausfuehrungsdatum\" — the day the \
                 Rechnungsabwicklung ends (DTM+203)"
                    .to_owned(),
            )
        })?;
    let grund = payload
        .get("grund")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let domain_cmd = RechnungsabwicklungCommand::SendBeendigung {
        sender: MarktpartnerCode::new(state.own_mp_id(&["LF", "MSB"], "")?),
        counterparty: MarktpartnerCode::new(counterparty),
        location_id: malo_id.to_string(),
        message_ref: MessageRef::new(crate::edifact_renderer::msg_ref_from_uuid(&format!(
            "WIMRA{}",
            uuid::Uuid::new_v4()
        ))),
        beendet_durch,
        ausfuehrungsdatum,
        grund,
    };
    // The workflow decides the column; the pre-send gate holds the ORDERS to
    // it before anything is written.
    {
        use mako_engine::workflow::Workflow as _;
        let out = WimRechnungsabwicklungWorkflow::handle(&Default::default(), domain_cmd.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    // Duplicate guard — one Beendigung in flight per MaLo. A settled process
    // (Bestellt/Beendet/Rejected) does not block; see `find_occupying_process`.
    let occupancy = find_occupying_process::<WimRechnungsabwicklungWorkflow>(
        state,
        malo_id.as_str(),
        mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    let workflow_id = WorkflowId::new(
        mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME,
        latest_format_version(),
    );

    // The counterparty's answer window on a Beendigung — the 17006 row of
    // `mako_fristen::antwort` (WiM Strom Teil 1 Kap. 3.6.3.5.2 Nr. 2), the
    // same window the ingest side registers when the Beendigung is inbound.
    let due_at = mako_fristen::deadline_at_werktage(
        time::OffsetDateTime::now_utc(),
        mako_fristen::antwort::RECHNUNGSABWICKLUNG_WERKTAGE,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let process_id = spawn_process::<WimRechnungsabwicklungWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(mako_wim::RECHNUNGSABWICKLUNG_DEADLINE_LABEL, due_at)],
        &[malo_id.as_str()],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Answer a received Beendigung (ORDRSP 19009 Zustimmung / 19010 Ablehnung).
///
/// Called for `wim.rechnungsabwicklung.zustimmen` / `.ablehnen` — the decision
/// the counterparty's EBD (`E_0206`/`E_0209`) checks is the operator's to
/// make, so it arrives here rather than being auto-echoed.
pub(super) async fn dispatch_wim_rechnungsabwicklung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    zustimmung: bool,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_wim::rechnungsabwicklung::BeendigungDurch;
    use mako_wim::{RechnungsabwicklungCommand, WimRechnungsabwicklungWorkflow};

    let malo_id = extract_malo_id(payload)?;
    // `SG2 AJT` is Muss: the code comes from `E_0206` (the MSB ended it, this
    // party is the LF) or `E_0209` (the LF ended it, this party is the MSB) —
    // ORDRSP AHB 1.1b Kap. 4.14, S. 58. The workflow checks it against the
    // tree and the cluster.
    let antwort_code = payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"antwort_code\" — E_0206 (as LF) or E_0209 (as MSB)"
                    .to_owned(),
            )
        })?
        .to_owned();
    // The answering role decides the tree. A deployment that plays only one
    // of the two needs no statement; one that plays both names it.
    let rollen = &state.configured_marktrollen;
    let ist = |r: &str| rollen.iter().any(|x| x.eq_ignore_ascii_case(r));
    let beendet_durch = match payload.get("rolle").and_then(|v| v.as_str()) {
        Some(r) if r.eq_ignore_ascii_case("lf") => BeendigungDurch::Msb,
        Some(r) if r.eq_ignore_ascii_case("msb") => BeendigungDurch::Lf,
        Some(other) => {
            return Err(DispatchError::InvalidPayload(format!(
                "\"rolle\" must be LF or MSB, not {other:?}"
            )));
        }
        None if ist("LF") && !ist("MSB") => BeendigungDurch::Msb,
        None if ist("MSB") && !ist("LF") => BeendigungDurch::Lf,
        None => {
            return Err(DispatchError::InvalidPayload(
                "this deployment plays both LF and MSB: state \"rolle\" (LF or MSB) — it \
                 picks E_0206 or E_0209"
                    .to_owned(),
            ));
        }
    };
    dispatch_to_process::<WimRechnungsabwicklungWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME,
        move || RechnungsabwicklungCommand::SendAntwort {
            zustimmung,
            antwort_code: antwort_code.clone(),
            beendet_durch,
            message_ref: MessageRef::new(format!("WIM-RA-RSP-{}", uuid::Uuid::new_v4())),
        },
    )
    .await
}

#[cfg(test)]
mod informationsempfaenger_tests {
    use super::informationsempfaenger;

    const MELO: &str = "DE0004096999000000000000000000009";
    const MALO: &str = "51238696012";
    const MSBA: &str = "9900000000010";
    const LF: &str = "9900000000027";

    /// A stand-in marktd: the Messlokation's MSB, its one Marktlokation and
    /// that Marktlokation's LF — each omitted when `None`, which marktd
    /// answers with an empty list or a 404.
    async fn marktd(
        msb: Option<&'static str>,
        lf: Option<&'static str>,
    ) -> mako_markt::marktd_client::MarktdClient {
        use axum::{Json, Router, http::StatusCode, routing::get};
        let app = Router::new()
            .route(
                "/api/v1/melos/{melo_id}/msb",
                get(move || async move {
                    match msb {
                        Some(m) => Ok(Json(serde_json::json!({ "msb_mp_id": m }))),
                        None => Err(StatusCode::NOT_FOUND),
                    }
                }),
            )
            .route(
                "/api/v1/melos/{id}/lokationen",
                get(|| async {
                    Json(serde_json::json!([{
                        "id": uuid::Uuid::nil(), "tenant": "t",
                        "von_id": MALO, "von_typ": "MALO",
                        "nach_id": MELO, "nach_typ": "MELO",
                        "valid_from": null, "valid_to": null, "data": {},
                    }]))
                }),
            )
            .route(
                "/api/v1/versorgung/{malo_id}",
                get(move || async move {
                    let zuordnungen = lf.map_or_else(Vec::new, |lf| {
                        vec![serde_json::json!({
                            "lf_mp_id": lf, "prozent": "100", "tranche_id": null,
                            "status": "Aktiv", "zuordnungsbeginn": "2026-01-01",
                            "zuordnungsende": null, "process_id": null,
                        })]
                    });
                    Json(serde_json::json!({
                        "malo_id": MALO, "lieferstatus": "Beliefert",
                        "zuordnungen": zuordnungen, "msb_mp_id": null,
                        "nb_mp_id": "9900357000004", "last_process_id": null,
                        "updated_at": "2026-11-01T00:00:00Z", "version": 1,
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stand-in marktd");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        mako_markt::marktd_client::MarktdClient::new(
            format!("http://{addr}"),
            secrecy::SecretString::from("test"),
            reqwest::Client::new(),
        )
    }

    /// The MSBA is the Messlokation's MSB on the confirmed Zuordnungsbeginn and
    /// the LF the one of its Marktlokation (WiM Teil 1 Kap. 2.3.2 Nr. 17 / 18).
    #[tokio::test]
    async fn the_msba_and_lf_come_from_marktd() {
        let m = marktd(Some(MSBA), Some(LF)).await;
        let e = informationsempfaenger(Some(&m), MELO, time::macros::date!(2026 - 12 - 01)).await;
        assert_eq!(e.msba.as_ref().map(|c| c.as_str()), Some(MSBA));
        assert_eq!(e.lf.as_ref().map(|c| c.as_str()), Some(LF));
    }

    /// What marktd cannot name stays `None`, so the lapse escalates it.
    #[tokio::test]
    async fn an_unknown_party_stays_unresolved() {
        let m = marktd(None, None).await;
        let e = informationsempfaenger(Some(&m), MELO, time::macros::date!(2026 - 12 - 01)).await;
        assert!(e.msba.is_none() && e.lf.is_none(), "{e:?}");
        let ohne = informationsempfaenger(None, MELO, time::macros::date!(2026 - 12 - 01)).await;
        assert!(ohne.msba.is_none() && ohne.lf.is_none());
    }
}
