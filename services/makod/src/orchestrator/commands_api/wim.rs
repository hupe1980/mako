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
    Box::pin(dispatch_wim_aperak(s, p))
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
        let identity = decision_identity(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "wim-invoic",
            p,
        )
        .await?;
        dispatch_to_identity::<WimInvoicWorkflow, _>(s, identity, &[], || {
            InvoicCommand::SettleInvoice {
                message_ref: message_ref.clone(),
            }
        })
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
        let identity = decision_identity(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "wim-invoic",
            p,
        )
        .await?;
        dispatch_to_identity::<WimInvoicWorkflow, _>(s, identity, &[], || {
            InvoicCommand::DisputeInvoice {
                message_ref: message_ref.clone(),
                reason: reason.clone(),
                antwort: antwort.clone(),
            }
        })
        .await
    })
}

/// The body of `wim.geraetewechsel.beauftragen`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceOrder {
    melo_id: MeloId,
    pid: u32,
    process_date: String,
    receiver_mp_id: String,
    transaktionsgrund: Option<String>,
    #[serde(default)]
    naechstmoeglich: bool,
    #[serde(default)]
    beauftragung: bool,
    kunde: Option<mako_markt::utilmd_stammdaten::Kunde>,
    ablesekarte: Option<mako_markt::utilmd_stammdaten::Kunde>,
    messlokationsadresse: Option<mako_markt::utilmd_stammdaten::Anschrift>,
    stammdaten: Option<mako_engine::payload::Stammdaten>,
}

/// The `SG12` an MSB-Wechsel order states, from the names and addresses the
/// caller holds — UTILMD AHB Strom 2.2 Kap. 10.1 (55039) and 10.2 (55042),
/// Gas 1.2 Kap. 6.1 and 6.2:
///
/// | Order | `NAD+Z07` Kunde des MSB | `NAD+Z08` Korrespondenzanschrift | `NAD+Z03` Messlokationsadresse | `NAD+Z05` Ablesekarte |
/// |---|---|---|---|---|
/// | Kündigung | Muss | – | Soll | – |
/// | Beginn | Muss | Muss | Soll | Muss |
/// | Ende | – | – | – | – |
///
/// A Verpflichtungsanfrage carries the Netzbetreiber's whole record instead
/// (Kap. 10.3 / 6.3), which the caller states as `stammdaten`. A fact the
/// column does not list is refused, not dropped.
fn auftrag_stammdaten(
    order: &DeviceOrder,
) -> Result<mako_engine::payload::Stammdaten, DispatchError> {
    use super::eog_stammdaten::{anschrift_elemente, c080, nad, name_of};
    let refuse = |why: String| Err(DispatchError::InvalidPayload(why));
    let pid = order.pid;
    let (kuendigung, beginn, verpflichtung) = (
        matches!(pid, 55_039 | 44_039),
        matches!(pid, 55_042 | 44_042),
        matches!(pid, 55_168 | 44_168),
    );
    for (key, stated, listed) in [
        ("naechstmoeglich", order.naechstmoeglich, kuendigung),
        ("beauftragung", order.beauftragung, beginn),
        ("kunde", order.kunde.is_some(), kuendigung || beginn),
        ("ablesekarte", order.ablesekarte.is_some(), beginn),
        (
            "messlokationsadresse",
            order.messlokationsadresse.is_some(),
            kuendigung || beginn,
        ),
        ("stammdaten", order.stammdaten.is_some(), verpflichtung),
    ] {
        if stated && !listed {
            return refuse(format!("the order {pid} carries no {key:?}"));
        }
    }
    if verpflichtung {
        return match &order.stammdaten {
            Some(record) if !record.is_empty() => Ok(record.clone()),
            _ => refuse(format!(
                "the Verpflichtungsanfrage {pid} carries the Netzbetreiber's record of the \
                 Messlokation; state it as \"stammdaten\" (UTILMD AHB Strom 2.2 Kap. 10.3, Gas \
                 1.2 Kap. 6.3)"
            )),
        };
    }
    let mut record = mako_engine::payload::Stammdaten::default();
    if !(kuendigung || beginn) {
        return Ok(record);
    }

    let mut fehlend = Vec::new();
    // BK6-24-174 Anlage 2a Kap. 2.3.2 Nr. 1: the MSBN states either that the
    // Anschlussnutzer commissioned it or, as gMSB, that it takes over for the
    // iMS-Umbau — which `ZJ4` says by itself.
    if beginn && !order.beauftragung && order.transaktionsgrund.as_deref() != Some("ZJ4") {
        fehlend.push(
            "beauftragung: true (the Versicherung that the Anschlussnutzer commissioned you, \
             AGR+9:Z04)",
        );
    }
    let name = |k: &Option<mako_markt::utilmd_stammdaten::Kunde>| k.as_ref().and_then(name_of);
    let adresse = |k: &Option<mako_markt::utilmd_stammdaten::Kunde>| {
        k.as_ref()
            .and_then(|k| k.anschrift.as_ref())
            .and_then(anschrift_elemente)
    };
    match name(&order.kunde) {
        Some((teile, format)) => {
            let bezeichnung = c080(&teile, format);
            record
                .sg12
                .push(nad("Z07", vec![], bezeichnung.clone(), None));
            if beginn {
                match adresse(&order.kunde) {
                    Some(a) => record.sg12.push(nad("Z08", vec![], bezeichnung, Some(&a))),
                    None => fehlend.push(
                        "kunde.anschrift with strasse, postleitzahl, ort and landescode \
                         (Korrespondenzanschrift, NAD+Z08)",
                    ),
                }
            }
        }
        None => fehlend.push("kunde with a nachname or an organisationsname (NAD+Z07)"),
    }
    // A Gas Anmeldung for an Einzug in Neuanlage names neither its Messlokation
    // nor a Gerät (`[78]`), so only the address says where it is.
    let neuanlage_gas = pid == 44_042 && order.transaktionsgrund.as_deref() == Some("E02");
    if neuanlage_gas && order.messlokationsadresse.is_none() {
        fehlend.push(
            "messlokationsadresse (a Neuanlage names no Messlokation, so NAD+Z03 identifies it)",
        );
    }
    if let Some(a) = &order.messlokationsadresse {
        match anschrift_elemente(a) {
            Some(a) => record.sg12.push(nad("Z03", vec![], vec![], Some(&a))),
            None => fehlend.push(
                "messlokationsadresse with strasse, postleitzahl, ort and landescode (NAD+Z03)",
            ),
        }
    }
    if beginn {
        match (name(&order.ablesekarte), adresse(&order.ablesekarte)) {
            (Some((teile, format)), Some(a)) => {
                record
                    .sg12
                    .push(nad("Z05", vec![], c080(&teile, format), Some(&a)));
            }
            _ => fehlend.push(
                "ablesekarte with its name and its whole anschrift (who receives the \
                 Ablesekarte, NAD+Z05)",
            ),
        }
    }
    if fehlend.is_empty() {
        Ok(record)
    } else {
        refuse(format!(
            "the order {pid} states facts the command must carry (UTILMD AHB Strom 2.2 Kap. \
             10.1/10.2, Gas 1.2 Kap. 6.1/6.2): {}",
            fehlend.join("; ")
        ))
    }
}

/// Spawn an outbound WiM MSB-Wechsel order (UTILMD 55039/55042/55051/55168,
/// Gas 44039/44042/44051/44168).
///
/// **Roles: NB or MSB** — the PID decides the direction and the answer's Frist
/// ([`mako_wim::antwort_frist_werktage`]):
///
/// | PID   | Process               | Von  | An   | Antwortfrist |
/// |-------|-----------------------|------|------|--------------|
/// | 55039 | Kündigung MSB         | MSBN | MSBA | 3 WT |
/// | 55042 | Anmeldung MSB         | MSBN | NB   | 5 WT |
/// | 55051 | Ende MSB (Abmeldung)  | MSBA | NB   | 7 WT |
/// | 55168 | Verpflichtungsanfrage | NB   | gMSB | 1 WT |
///
/// What each order carries beside its Messlokation and date is
/// [`auftrag_stammdaten`]'s table. The rendered message passes the pre-send
/// gate before anything is written, so an order that is accepted is one that
/// can be sent. Business key = `melo_id`.
pub(super) async fn dispatch_wim_geraetewechsel_beauftragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let order: DeviceOrder = device_body(payload)?;
    let pid_code = order.pid;
    if !mako_wim::DEVICE_CHANGE_PIDS.contains(&pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "unsupported WiM MSB-Wechsel PID {pid_code}; expected one of {:?}",
            mako_wim::DEVICE_CHANGE_PIDS
        )));
    }
    let stammdaten = auftrag_stammdaten(&order)?;
    let day = parse_process_date(&order.process_date)?;
    let process_date = format!("{:04}{:02}{:02}", day.year(), day.month() as u8, day.day());
    let angaben = mako_wim::geraetewechsel::Auftragsangaben {
        transaktionsgrund: order.transaktionsgrund,
        naechstmoeglich: order.naechstmoeglich,
        beauftragung: order.beauftragung,
        stammdaten,
    };
    let (melo_id, receiver_mp_id) = (MeLo::new(order.melo_id.as_ref()), order.receiver_mp_id);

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
        angaben,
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

    let version = latest_format_version();
    {
        use mako_engine::workflow::Workflow as _;
        let output = WimDeviceChangeWorkflow::handle(&Default::default(), domain_cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, &version, &output.outbox)?;
    }
    let workflow_id = WorkflowId::new(mako_wim::WORKFLOW_NAME, version);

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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceDecision {
    melo_id: MeloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
    #[serde(alias = "antwort_code")]
    antwortcode: Option<String>,
    #[serde(alias = "reason")]
    bemerkung: Option<String>,
    abweichender_termin: Option<String>,
    closure_includes_malo: Option<bool>,
    kuendigungsfrist: Option<mako_engine::payload::Kuendigungsfrist>,
    kuendigungstermin: Option<mako_engine::payload::Kuendigungstermin>,
    stammdaten: Option<mako_engine::payload::Stammdaten>,
    #[serde(rename = "auto_stp")]
    _auto_stp: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceAcknowledgement {
    melo_id: MeloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
    #[serde(rename = "positiv", alias = "positive")]
    positive: bool,
    reason: Option<String>,
}

fn device_body<T: serde::de::DeserializeOwned>(
    payload: &serde_json::Value,
) -> Result<T, DispatchError> {
    if payload
        .as_object()
        .is_some_and(|obj| obj.values().any(serde_json::Value::is_null))
    {
        return Err(DispatchError::InvalidPayload(
            "omit absent WiM answer fields instead of sending null".into(),
        ));
    }
    serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceAction {
    Acknowledge,
    Answer,
    Report,
    Assign,
}

/// Only an obligation open for this action can be a candidate.
async fn device_target(
    state: &CommandsApiState,
    melo: &str,
    process_id: Option<ProcessId>,
    requested: Option<&mako_service::market_reference::MarketReference>,
    action: DeviceAction,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    use mako_engine::process::Process;
    use mako_wim::DeviceChangeState as S;
    let selected_party = ROLLE
        .try_with(|role| state.parties.mp_id_for_role(role))
        .ok();
    let mut candidates = Vec::new();
    let registry = state.store.as_process_registry();
    let mut found = registry.lookup_correlated(state.tenant_id, melo).await?;
    // An order that named only the Gerät is registered under its reference.
    if let Some(reference) = requested {
        found.extend(
            registry
                .lookup_correlated(state.tenant_id, &reference.key(""))
                .await?,
        );
    }
    for identity in found {
        if identity.workflow_id.name.as_ref() != mako_wim::WORKFLOW_NAME
            || process_id.is_some_and(|id| id != identity.process_id)
        {
            continue;
        }
        let process = Process::<WimDeviceChangeWorkflow, _>::from_identity(
            state.store.clone(),
            identity.clone(),
        );
        let current = process.state().await?;
        let data = match (current.offen(), action) {
            (S::ValidationPassed(d), DeviceAction::Acknowledge | DeviceAction::Answer)
            | (S::AperakSent(d), DeviceAction::Answer) => d,
            (S::AuftragBestaetigt(d), DeviceAction::Report)
                if d.received_at.is_none() && d.document_number.is_none() =>
            {
                d
            }
            (S::GesamtvorgangGemeldet(d), DeviceAction::Assign) if d.received_at.is_some() => d,
            _ => continue,
        };
        let named = data.melo_id.as_str();
        if !named.is_empty() && named != melo || data.device_category.is_some() {
            continue;
        }
        if matches!(action, DeviceAction::Report | DeviceAction::Assign)
            && !matches!(data.pruefidentifikator.as_u32(), 55042 | 44042)
        {
            continue;
        }
        let msb = data.incoming_msb.as_str();
        let nb = data.grid_operator.as_str();
        let own = if action == DeviceAction::Report {
            msb
        } else {
            nb
        };
        if !state.parties.is_own_mp_id(own) || selected_party.is_some_and(|id| id != Some(own)) {
            continue;
        }
        let Some(reference) = device_reference(data, action) else {
            return Err(DispatchError::InvalidPayload(
                "an open WiM transaction lacks its original address".into(),
            ));
        };
        let role = if action == DeviceAction::Report {
            &reference.sender.role
        } else {
            &reference.receiver.role
        };
        if state.parties.ahb_rolle(own) == Some(role.as_str()) {
            candidates.push((identity, reference));
        }
    }
    super::select_market_reference(candidates, requested)
}

fn device_reference(
    data: &mako_wim::geraetewechsel::DeviceChangeData,
    action: DeviceAction,
) -> Option<mako_service::market_reference::MarketReference> {
    use mako_service::market_reference::Direction;
    let msb = data.incoming_msb.as_str();
    let nb = data.grid_operator.as_str();
    if action == DeviceAction::Assign {
        let report = data.gesamtvorgang_referenz.as_ref()?;
        let mut reference = crate::orchestrator::market_reference::order(
            Direction::Inbound,
            (msb, "MSB"),
            (nb, "NB"),
            &report.dokumentennummer,
            21010,
        );
        reference.transaction = Some(report.vorgangsnummer.clone());
        return reference.is_valid().then_some(reference);
    }
    // The outbound UTILMD builder uses the message reference as BGM.
    let outbound = action == DeviceAction::Report;
    let mut reference = crate::orchestrator::market_reference::device_change(
        data.pruefidentifikator.as_u32(),
        msb,
        nb,
        if outbound {
            data.message_ref.as_str()
        } else {
            data.document_number.as_deref()?
        },
        data.vorgangsnummer.as_deref()?,
    )?;
    if outbound {
        reference.direction = Direction::Outbound;
    }
    Some(reference)
}

/// Called for `wim.geraetewechsel.bestaetigen` and `wim.geraetewechsel.ablehnen`.
///
/// | Payload field | Required | Meaning |
/// |---|---|---|
/// | `melo_id` | yes | Business key of the process being answered |
/// | `antwortcode` | on Ablehnung | `SG4 STS+E01` DE 9013, from the process's EBD |
/// | `bemerkung` | no | A note on the process, never sent: no WiM answer column lists an `FTX` |
/// | `abweichender_termin` | with `Z01`/`Z12`/`Z14` | The date the answer names |
/// | `kuendigungsfrist` | with `Z12` | `SG4 DTM+Z01`, the notice period as `ZZRB` (`03MQ`) |
/// | `kuendigungstermin` | with a Frist ending in `T` | `SG4 DTM+Z10`, `MMDD` |
/// | `stammdaten` | on a Bestätigung of 55039/55042/55168 and their Gas twins | The sender's record of the Messlokation |
/// | `closure_includes_malo` | on a 55052 of a `Z33` | Whether the Marktlokation closes too |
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
    let DeviceDecision {
        melo_id,
        process_id,
        market_reference,
        antwortcode,
        bemerkung,
        abweichender_termin,
        closure_includes_malo,
        kuendigungsfrist,
        kuendigungstermin,
        stammdaten,
        ..
    } = device_body(payload)?;
    let vertragsbindung = match (kuendigungsfrist, kuendigungstermin) {
        (Some(frist), termin) => Some(mako_wim::geraetewechsel::Vertragsbindung { frist, termin }),
        (None, None) => None,
        (None, Some(_)) => {
            return Err(DispatchError::InvalidPayload(
                "kuendigungstermin is stated beside the kuendigungsfrist that runs to it".into(),
            ));
        }
    };
    let abweichender_termin = abweichender_termin
        .as_deref()
        .map(parse_process_date)
        .transpose()?
        .map(|d| format!("{:04}{:02}{:02}", d.year(), d.month() as u8, d.day()));

    if !bestaetigt && antwortcode.is_none() {
        return Err(DispatchError::InvalidPayload(
            "an Ablehnung requires an antwortcode from the applicable Entscheidungsbaum".to_owned(),
        ));
    }

    // The default Zustimmung depends on which process is being answered, and
    // only the process knows its PID — so resolve it inside the closure
    // against the loaded state rather than guessing here.
    let identity = device_target(
        state,
        &melo_id,
        process_id,
        market_reference.as_ref(),
        DeviceAction::Answer,
    )
    .await?;
    let melo = melo_id.to_string();
    let outcome = dispatch_to_identity_in_version::<WimDeviceChangeWorkflow, _>(
        state,
        identity.clone(),
        // An order that named no Messlokation is found by it from here on.
        &[&melo_id],
        move |st, version| {
            let code = match antwortcode.clone() {
                Some(c) => c,
                None => default_zustimmung_for(st.offen()).ok_or_else(|| {
                    DispatchError::InvalidPayload("the process owes no answer".into())
                })?,
            };
            let Some(request) = offene_anfrage(st.offen()) else {
                return Err(DispatchError::InvalidPayload(
                    "the process owes no answer".into(),
                ));
            };
            let antwort = mako_wim::geraetewechsel::antwort_pid_for(request, bestaetigt);
            let traegt = antwort.is_some_and(mako_wim::geraetewechsel::antwort_traegt_stammdaten);
            if traegt && stammdaten.as_ref().is_none_or(|s| s.is_empty()) {
                return Err(DispatchError::InvalidPayload(format!(
                    "the Bestätigung of a {request} carries the sender's record of the \
                     Messlokation; state it as \"stammdaten\" (UTILMD AHB Strom 2.2 Kap. \
                     10.1–10.3, Gas 1.2 Kap. 6.1–6.3)"
                )));
            }
            let command = DeviceChangeCommand::DispatchAntwort {
                messlokation: Some(MeLo::new(&*melo)),
                bestaetigt,
                antwort_code: code,
                bemerkung: bemerkung.clone(),
                closure_includes_malo,
                abweichender_termin: abweichender_termin.clone(),
                vertragsbindung: vertragsbindung.clone(),
                stammdaten: stammdaten.clone(),
            };
            use mako_engine::workflow::Workflow as _;
            let output = WimDeviceChangeWorkflow::handle(st, command.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, version, &output.outbox)?;
            Ok(command)
        },
    )
    .await?;
    if bestaetigt {
        record_informationsempfaenger(state, &melo_id, identity).await;
    }
    Ok(outcome)
}

/// After a confirmed Beginn Messstellenbetrieb (55042 / 44042), record whom a
/// 21013 informs beside the MSBN: the MSBA (WiM Teil 1 Kap. 2.3.2 Nr. 17) and
/// the LF (Nr. 18), as marktd holds them on the confirmed Zuordnungsbeginn.
///
/// Best effort by design: the Bestätigung is already sent, and a party not
/// recorded here is escalated by name when the 21013 falls due, not dropped.
async fn record_informationsempfaenger(
    state: &CommandsApiState,
    melo_id: &str,
    identity: mako_engine::ids::ProcessIdentity,
) {
    use mako_wim::DeviceChangeState as S;
    let process = mako_engine::process::Process::<WimDeviceChangeWorkflow, _>::from_identity(
        state.store.clone(),
        identity.clone(),
    );
    let Ok(S::AntwortGesendet(data)) = process.state().await else {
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
    if let Err(e) = dispatch_to_identity::<WimDeviceChangeWorkflow, _>(state, identity, &[], || {
        DeviceChangeCommand::RecordInformationsempfaenger { empfaenger }
    })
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

/// The Prüfidentifikator of the inbound order that still awaits its answer.
fn offene_anfrage(state: &mako_wim::DeviceChangeState) -> Option<u32> {
    use mako_wim::DeviceChangeState as S;
    match state {
        S::ValidationPassed(d) | S::AperakSent(d) => Some(d.pruefidentifikator.as_u32()),
        _ => None,
    }
}

/// The unconditional Zustimmung code for whichever MSB-Wechsel process this
/// stream is running.
fn default_zustimmung_for(state: &mako_wim::DeviceChangeState) -> Option<String> {
    let ebd = mako_wim::geraetewechsel::wim_ebd(offene_anfrage(state)?)?;
    // Named on the tree rather than inferred: `E_0202` publishes both `E15`
    // and `Z01` as Muss with no Bedingung, and picking `Z01` for a plain
    // acceptance asserts a Terminänderung that did not happen.
    let code = match ebd {
        mako_pruefung::codes::EBD_WEITERVERPFLICHTUNG => "Z13",
        _ => "E15",
    };
    mako_pruefung::codes::lookup(ebd, code).map(|c| c.code.to_owned())
}

fn process_date_field(
    payload: &serde_json::Value,
    key: &str,
) -> Result<Option<String>, DispatchError> {
    let Some(value) = payload.get(key) else {
        return Ok(None);
    };
    let date = value.as_str().and_then(parse_yyyymmdd).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "{key} must be a date in YYYY-MM-DD or YYYYMMDD form"
        ))
    })?;
    Ok(Some(format!(
        "{:04}{:02}{:02}",
        date.year(),
        date.month() as u8,
        date.day()
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportBody {
    melo_id: MeloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
    erfolgreich: bool,
    zuordnungsbeginn: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignmentBody {
    melo_id: MeloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
}

/// The MSBN reports the outcome of the confirmed assignment order.
pub(super) async fn dispatch_wim_gesamtvorgang(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let ReportBody {
        melo_id,
        process_id,
        market_reference,
        erfolgreich,
        zuordnungsbeginn,
    } = device_body(payload)?;
    let zuordnungsbeginn = zuordnungsbeginn
        .as_deref()
        .map(parse_process_date)
        .transpose()?
        .map(|d| format!("{:04}{:02}{:02}", d.year(), d.month() as u8, d.day()));
    if !erfolgreich && zuordnungsbeginn.is_some() {
        return Err(DispatchError::InvalidPayload(
            "a failed Gesamtvorgang cannot assign a start date".into(),
        ));
    }
    if erfolgreich && zuordnungsbeginn.is_none() {
        return Err(DispatchError::InvalidPayload(
            "an erfolgreicher Gesamtvorgang must carry \"zuordnungsbeginn\" — the NB assigns \
             the MSBN from that day, 00:00 Uhr (WiM Teil 1 Kap. 2.1.1)"
                .to_owned(),
        ));
    }
    let document_id = uuid::Uuid::new_v4().simple().to_string();
    let identity = device_target(
        state,
        &melo_id,
        process_id,
        market_reference.as_ref(),
        DeviceAction::Report,
    )
    .await?;
    dispatch_to_identity::<WimDeviceChangeWorkflow, _>(state, identity, &[], move || {
        DeviceChangeCommand::MeldeGesamtvorgang {
            document_id: document_id.clone(),
            erfolgreich,
            zuordnungsbeginn: zuordnungsbeginn.clone(),
        }
    })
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
    let AssignmentBody {
        melo_id,
        process_id,
        market_reference,
    } = device_body(payload)?;
    let identity = device_target(
        state,
        &melo_id,
        process_id,
        market_reference.as_ref(),
        DeviceAction::Assign,
    )
    .await?;
    dispatch_to_identity::<WimDeviceChangeWorkflow, _>(state, identity, &[], move || {
        DeviceChangeCommand::DispatchZuordnung { zugeordnet }
    })
    .await
}

/// Dispatch the technical APERAK on a WiM MSB-Wechsel process.
///
/// Separate from [`dispatch_wim_antwort`] on purpose: two messages, two
/// Fristen (45 min vs. 3/5/7/1 Werktage), two decisions.
pub(super) async fn dispatch_wim_aperak(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let DeviceAcknowledgement {
        melo_id,
        process_id,
        market_reference,
        reason,
        positive,
    } = device_body(payload)?;
    let identity = device_target(
        state,
        &melo_id,
        process_id,
        market_reference.as_ref(),
        DeviceAction::Acknowledge,
    )
    .await?;
    dispatch_to_identity::<WimDeviceChangeWorkflow, _>(state, identity, &[], move || {
        DeviceChangeCommand::DispatchAperak {
            positive,
            reason: reason.clone(),
        }
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContinuationAnswer {
    melo_id: MeloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
    #[serde(alias = "antwort_code")]
    antwortcode: Option<String>,
    abweichender_termin: Option<String>,
    bestaetigtes_zuordnungsende: Option<String>,
    abmeldegrund: Option<String>,
    bereits_ausgeschoepft: Option<bool>,
}

/// Answer one addressed ORDERS 17002 under the MSBA's authenticated market role.
pub(super) async fn dispatch_wim_weiterverpflichtung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_wim::weiterverpflichtung::{
        WORKFLOW_NAME, WeiterverpflichtungState, WimWeiterverpflichtungWorkflow,
    };
    let body: ContinuationAnswer = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let role = ROLLE
        .try_with(Clone::clone)
        .unwrap_or_else(|_| "MSB".into());
    let location = body.melo_id.as_ref();
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(location)
        .await;
    let identity = super::msb_antworten::select_open_reference::<WimWeiterverpflichtungWorkflow>(
        state,
        location,
        WORKFLOW_NAME,
        body.market_reference.as_ref(),
        |current| {
            let WeiterverpflichtungState::AuftragEmpfangen(order) = current.offen() else {
                return None;
            };
            if order.melo_id.as_str() != location
                || !crate::adapters::continuation_responder(
                    &state.parties,
                    &role,
                    order.msba.as_str(),
                )
            {
                return None;
            }
            Some(crate::orchestrator::market_reference::continuation_order(
                order.nb.as_str(),
                order.msba.as_str(),
                &order.dokumentennummer,
            ))
        },
    )
    .await?;
    dispatch_to_identity_in_version::<WimWeiterverpflichtungWorkflow, _>(
        state,
        identity,
        &[],
        |current, fv| {
            let WeiterverpflichtungState::AuftragEmpfangen(order) = current.offen() else {
                return Err(DispatchError::InvalidPayload(
                    "the continuation order owes no answer".into(),
                ));
            };
            let command = body.decision(order)?;
            let out = WimWeiterverpflichtungWorkflow::handle(current, command.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(command)
        },
    )
    .await
}

impl ContinuationAnswer {
    fn decision(
        &self,
        order: &mako_wim::weiterverpflichtung::WeiterverpflichtungData,
    ) -> Result<mako_wim::WeiterverpflichtungCommand, DispatchError> {
        use mako_pruefung::msb::types::{Abmeldegrund, WeiterverpflichtungAuftrag};
        let inputs = (
            self.bestaetigtes_zuordnungsende.as_deref(),
            self.abmeldegrund.as_deref(),
            self.antwortcode.as_deref(),
        );
        let (antwort_code, abweichender_termin) = match inputs {
            (Some(end), Some(reason), None) if self.abweichender_termin.is_none() => {
                let grund = match reason {
                    "anschlussnutzerwechsel" => Abmeldegrund::AnschlussnutzerWechsel,
                    "vertragsende" => Abmeldegrund::VertragsEnde,
                    "ausserbetriebnahme" => Abmeldegrund::Ausserbetriebnahme,
                    _ => return Err(DispatchError::InvalidPayload(
                        format!("unknown abmeldegrund {reason:?}"),
                    )),
                };
                let request = WeiterverpflichtungAuftrag {
                    melo_id: order.melo_id.as_str().to_owned(),
                    bestaetigtes_zuordnungsende: parse_process_date(end)?,
                    verschobenes_zuordnungsende: parse_process_date(
                        &order.verschobenes_zuordnungsende,
                    )?,
                    sparte: match order.sparte {
                        mako_engine::types::Sparte::Strom => mako_pruefung::msb::types::Sparte::Strom,
                        mako_engine::types::Sparte::Gas => mako_pruefung::msb::types::Sparte::Gas,
                    },
                    grund,
                    bereits_ausgeschoepft: self.bereits_ausgeschoepft.unwrap_or(false),
                };
                let detail = match mako_pruefung::msb::pruefe_weiterverpflichtung(&request) {
                    mako_pruefung::MsbEntscheidung::Accept(d) => d,
                    mako_pruefung::MsbEntscheidung::Reject(r) => r.antwort,
                    mako_pruefung::MsbEntscheidung::Escalate { reason } => {
                        return Err(DispatchError::InvalidPayload(reason));
                    }
                };
                (detail.antwortcode, detail.abweichender_termin)
            }
            (None, None, Some(code)) if self.bereits_ausgeschoepft.is_none() => (
                code.to_owned(),
                self.abweichender_termin.as_deref().map(parse_process_date).transpose()?,
            ),
            _ => return Err(DispatchError::InvalidPayload(
                "supply bestaetigtes_zuordnungsende and abmeldegrund for the calculated answer, or an explicit antwortcode".into(),
            )),
        };
        Ok(mako_wim::WeiterverpflichtungCommand::DispatchAntwort {
            antwort_code,
            abweichender_termin: abweichender_termin
                .map(|d| format!("{:04}{:02}{:02}", d.year(), u8::from(d.month()), d.day())),
        })
    }
}

fn parse_process_date(raw: &str) -> Result<time::Date, DispatchError> {
    parse_yyyymmdd(raw).ok_or_else(|| {
        DispatchError::InvalidPayload(format!("expected YYYY-MM-DD or YYYYMMDD, got {raw:?}"))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectionBody {
    nachricht: String,
    messtechnik: Option<String>,
    sparte: Option<mako_engine::types::Sparte>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoticeBody {
    process_id: mako_engine::ids::ProcessId,
    source_melo: String,
    nachricht: String,
}

pub(super) fn cmd_inspection_notice<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        use edi_energy::EdiEnergyMessage as _;
        use mako_wim::insrpt::{INSRPT_INFORMATIONS_PIDS, ReviewedInspection, WORKFLOW_NAME};
        let body: NoticeBody = mako_service::json_from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let identity = find_correlated_identity(
            state,
            &body.source_melo,
            WORKFLOW_NAME,
            Some(body.process_id),
        )
        .await?;
        let profile = quotation_profile(
            edi_energy::MessageType::Insrpt,
            &identity.workflow_id.format_version,
        )?;
        let msg = edi_energy::parse(body.nachricht.as_bytes())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let pid = msg
            .detect_pruefidentifikator()
            .ok()
            .map(|p| p.as_u32())
            .filter(|p| INSRPT_INFORMATIONS_PIDS.contains(p))
            .ok_or_else(|| {
                DispatchError::InvalidPayload("expected an INSRPT information PID".into())
            })?;
        let report = ReviewedInspection::parse(body.nachricht, profile, pid)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        if report.address().0 != state.own_mp_id(&["MSB"], "rolle")? {
            return Err(DispatchError::InvalidPayload(
                "notice sender must be the acting MSB".into(),
            ));
        }
        dispatch_to_identity::<WimInsrptWorkflow, _>(state, identity, &[], || {
            StoerungsmeldungCommand::DispatchInformationsmeldung { report }
        })
        .await
    })
}

pub(super) fn cmd_inspection_open<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_inspection(s, p, 23001))
}

pub(super) async fn dispatch_wim_stoerung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    confirmed: bool,
) -> Result<DispatchOutcome, DispatchError> {
    dispatch_inspection(state, payload, if confirmed { 23004 } else { 23003 }).await
}

pub(super) async fn dispatch_wim_stoerung_ergebnisbericht(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    dispatch_inspection(state, payload, 23008).await
}

async fn dispatch_inspection(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid: u32,
) -> Result<DispatchOutcome, DispatchError> {
    use crate::orchestrator::market_reference::inspection_key;
    use mako_service::market_reference::Direction;
    use mako_wim::insrpt::{ReviewedInspection, WORKFLOW_NAME};
    let body: InspectionBody = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let msg = edi_energy::parse(body.nachricht.as_bytes())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let edi_energy::AnyMessage::Insrpt(i) = &msg else {
        return Err(DispatchError::InvalidPayload("expected INSRPT".into()));
    };
    let tx = i.transaction(pid).ok_or_else(|| {
        DispatchError::InvalidPayload("expected one inspection DOC and its SG4 reference".into())
    })?;
    let own = if pid == 23001 {
        ROLLE
            .try_with(|role| state.own_mp_id(&[role.as_ref()], "rolle"))
            .unwrap_or_else(|_| state.own_mp_id(&["LF", "NB", "MSB"], "rolle"))?
    } else {
        state.own_mp_id(&["MSB"], "rolle")?
    };
    if tx.sender != own {
        return Err(DispatchError::InvalidPayload(
            "inspection sender must be the acting market participant".into(),
        ));
    };
    let original = tx.original;
    let issued_key = inspection_key(
        Direction::Outbound,
        pid,
        tx.sender,
        tx.receiver,
        (tx.location, tx.affected_meter),
        tx.transaction,
    );
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&issued_key)
        .await;
    if let Some(id) = super::correlated_owner(state, &issued_key, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: id.process_id,
            malo_id: tx.location.into(),
        });
    }
    if pid == 23001 {
        let fv = latest_format_version();
        let profile = quotation_profile(edi_energy::MessageType::Insrpt, &fv)?;
        let report = ReviewedInspection::parse(body.nachricht, profile, pid)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let sparte = body.sparte.ok_or_else(|| {
            DispatchError::InvalidPayload("the reporting party must state sparte".into())
        })?;
        let cmd = StoerungsmeldungCommand::Open { report, sparte };
        if probe::active() {
            return rehearse_resume::<WimInsrptWorkflow>(&Default::default(), &fv, cmd);
        }
        let process_id = spawn_process::<WimInsrptWorkflow>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(WORKFLOW_NAME, fv.as_str()),
            cmd,
            &[],
            &[&issued_key, tx.location],
        )
        .await?;
        return Ok(DispatchOutcome::Spawned { process_id });
    }
    let original = original.ok_or_else(|| {
        DispatchError::InvalidPayload("answer has no original inspection transaction".into())
    })?;
    let key = if pid == 23008 {
        inspection_key(
            Direction::Outbound,
            23004,
            tx.sender,
            tx.receiver,
            (tx.location, tx.affected_meter),
            original,
        )
    } else {
        inspection_key(
            Direction::Inbound,
            23001,
            tx.receiver,
            tx.sender,
            (tx.location, tx.affected_meter),
            original,
        )
    };
    let identity = find_identity(state, &key, WORKFLOW_NAME).await?;
    let profile = quotation_profile(
        edi_energy::MessageType::Insrpt,
        &identity.workflow_id.format_version,
    )?;
    let report = ReviewedInspection::parse(body.nachricht, profile, pid)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let command = if pid == 23008 {
        StoerungsmeldungCommand::DispatchErgebnisbericht { report }
    } else {
        let messtechnik = body
            .messtechnik
            .as_deref()
            .map(messtechnik_from)
            .transpose()?;
        StoerungsmeldungCommand::DispatchAntwort {
            report,
            sent_at: time::OffsetDateTime::now_utc(),
            messtechnik,
        }
    };
    dispatch_to_identity::<WimInsrptWorkflow, _>(state, identity, &[&issued_key], || command).await
}

fn messtechnik_from(value: &str) -> Result<Messtechnik, DispatchError> {
    match value {
        "rlm-oder-ims-ms-hs" => Ok(Messtechnik::RlmOderImsMsHs),
        "kme-ohne-rlm" => Ok(Messtechnik::KmeOhneRlm),
        "rlm-oder-ims-ns" => Ok(Messtechnik::RlmOderImsNs),
        other => Err(DispatchError::InvalidPayload(format!(
            "\"messtechnik\" must be one of kme-ohne-rlm, rlm-oder-ims-ns, \
             rlm-oder-ims-ms-hs; got {other:?}"
        ))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommercialReplyBody {
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<mako_service::market_reference::MarketReference>,
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<ProcessId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    location_id: Option<String>,
    #[serde(default, deserialize_with = "super::present_selector")]
    melo_id: Option<MeloId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    malo_id: Option<MaloId>,
    nachricht: String,
}

async fn open_price_request(
    state: &CommandsApiState,
    issuer: &str,
    location: &str,
    process_id: Option<ProcessId>,
    requested: Option<&mako_service::market_reference::MarketReference>,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    use mako_service::market_reference::Direction;
    use mako_wim::preisanfrage::PreisanfrageState;

    let candidates = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, location)
        .await?;
    let mut eligible = Vec::new();
    for candidate in candidates.into_iter().filter(|c| {
        c.workflow_id.name.as_ref() == mako_wim::PREISANFRAGE_WORKFLOW_NAME
            && process_id.is_none_or(|id| c.process_id == id)
    }) {
        let process = mako_engine::process::Process::<WimPreisanfrageWorkflow, _>::from_identity(
            state.store.clone(),
            candidate.clone(),
        );
        let current = process.state().await?;
        let PreisanfrageState::ValidationPassed(data) = current.offen() else {
            continue;
        };
        if issuer != data.receiver.as_str() || data.original.location != location {
            continue;
        }
        let pid = data.pruefidentifikator.as_u32();
        let role = match pid {
            35001 => "MSB",
            35002 => "LF",
            _ => {
                let Some(role) = data.requester_role else {
                    // A missing role cannot authorize a reply or block a different original.
                    if requested.is_some_and(|r| {
                        r.document != data.original.document.as_str()
                            || r.sender.id != data.sender.as_str()
                            || r.pruefidentifikator.as_deref() != Some(pid.to_string().as_str())
                    }) {
                        continue;
                    }
                    return Err(DispatchError::InvalidPayload(
                        "the original request must establish its requester role".into(),
                    ));
                };
                role.as_code()
            }
        };
        let reference = crate::orchestrator::market_reference::order(
            Direction::Inbound,
            (data.sender.as_str(), role),
            (data.receiver.as_str(), "MSB"),
            data.original.document.as_str(),
            pid,
        );
        eligible.push((candidate, reference));
    }
    super::select_market_reference(eligible, requested)
}

/// Issue an approved market response for one addressed request.
pub(super) async fn dispatch_price_reply(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    kind: edi_energy::MessageType,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::marktrolle::Marktrolle;
    use mako_wim::preisanfrage::{PreisanfrageState, ReviewedPriceRefusal};

    let body: CommercialReplyBody = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let location = extract_location(
        body.location_id.as_deref(),
        body.melo_id.as_ref(),
        body.malo_id.as_ref(),
    )?;
    let issuer = ROLLE
        .try_with(|r| {
            if crate::party_registry::ahb_rolle(r) != Some("MSB") {
                return None;
            }
            state.parties.mp_id_for_role_or_sole(r)
        })
        .unwrap_or_else(|_| state.parties.mp_id_for_role_or_sole("MSB"))
        .ok_or_else(|| {
            DispatchError::InvalidPayload("the answering role must identify its own MSB".into())
        })?;
    let identity = open_price_request(
        state,
        issuer,
        &location,
        body.process_id,
        body.market_reference.as_ref(),
    )
    .await?;
    let process = mako_engine::process::Process::<WimPreisanfrageWorkflow, _>::from_identity(
        state.store.clone(),
        identity.clone(),
    );
    let current = process.state().await?;
    let fv = &identity.workflow_id.format_version;
    let PreisanfrageState::ValidationPassed(data) = current.offen() else {
        return Err(DispatchError::InvalidPayload(
            "no outstanding request".into(),
        ));
    };
    let profile = quotation_profile(kind, fv)?;
    let cmd = if kind == edi_energy::MessageType::Iftsta {
        let Some(role @ (Marktrolle::Lf | Marktrolle::Nb)) = data.requester_role else {
            return Err(DispatchError::InvalidPayload(
                "the original request must establish its LF or NB role before it can be refused"
                    .into(),
            ));
        };
        let reviewed = ReviewedPriceRefusal::parse(body.nachricht, profile, role)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        PreisanfrageCommand::SendRefusal {
            reviewed,
            issued: mako_fristen::heute(),
        }
    } else {
        let pid = mako_wim::preisanfrage::quotes_response_pid(data.pruefidentifikator.as_u32())
            .ok_or_else(|| DispatchError::InvalidPayload("unknown quotation request".into()))?;
        let offer = edi_energy::builders::QuotationDocument::parse(
            &body.nachricht,
            profile,
            pid.as_u32(),
            (data.receiver.as_str(), data.sender.as_str()),
            &data.original.location,
            Some(data.original.document.as_str()),
            data.requester_role.map(|r| r.as_code()),
        )
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        PreisanfrageCommand::SendAngebot(offer)
    };
    let output =
        <WimPreisanfrageWorkflow as mako_engine::workflow::Workflow>::handle(&current, cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &output.outbox)?;
    let offer_key = match &cmd {
        PreisanfrageCommand::SendAngebot(offer) if offer.pid() == 15002 => {
            Some(crate::orchestrator::market_reference::billing_offer_key(
                data.receiver.as_str(),
                data.sender.as_str(),
                &data.original.location,
                offer.document_id(),
            ))
        }
        PreisanfrageCommand::SendAngebot(offer) if offer.pid() == 15004 => Some(
            crate::orchestrator::market_reference::configuration_offer_key(
                mako_service::market_reference::Direction::Outbound,
                data.receiver.as_str(),
                data.sender.as_str(),
                offer.document_id(),
            ),
        ),
        _ => None,
    };
    dispatch_to_identity::<WimPreisanfrageWorkflow, _>(
        state,
        identity,
        offer_key.as_deref().as_slice(),
        || cmd,
    )
    .await
}

fn quotation_profile(
    message: edi_energy::MessageType,
    fv: &mako_engine::version::FormatVersion,
) -> Result<&'static edi_energy::Profile, DispatchError> {
    fv.date()
        .and_then(|date| {
            edi_energy::ReleaseRegistry::global().profile_for_date_and_track(
                message,
                date,
                edi_energy::ReleaseTrack::Short,
            )
        })
        .ok_or_else(|| DispatchError::InvalidPayload(format!("missing {message} profile for {fv}")))
}

fn extract_location(
    location: Option<&str>,
    melo: Option<&MeloId>,
    malo: Option<&MaloId>,
) -> Result<String, DispatchError> {
    match (location, melo, malo) {
        (Some(location), None, None) if !location.trim().is_empty() => Ok(location.to_owned()),
        (None, Some(id), None) => Ok(id.as_ref().to_owned()),
        (None, None, Some(id)) => Ok(id.as_ref().to_owned()),
        _ => Err(DispatchError::InvalidPayload(
            "name exactly one location_id, melo_id or malo_id".into(),
        )),
    }
}

/// Body of `wim.preisanfrage.anfragen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreisanfrageBody {
    /// Complete commercial REQOTE, UNH through UNT.
    nachricht: Option<String>,
    /// Original location identifier.
    #[serde(default, deserialize_with = "super::present_selector")]
    location_id: Option<String>,
    /// Required for the equipment takeover quotation.
    takeover: Option<mako_wim::preisanfrage::TakeoverRequest>,
    /// REQOTE Prüfidentifikator: 35001, 35002, 35004 or 35005.
    pid: u32,
    /// MP-ID of the MSB asked for the Angebot.
    empfaenger_mp_id: String,
    /// The Messlokation the Anfrage addresses.
    #[serde(default, deserialize_with = "super::present_selector")]
    melo_id: Option<MeloId>,
    /// The Marktlokation the Anfrage addresses.
    #[serde(default, deserialize_with = "super::present_selector")]
    malo_id: Option<MaloId>,
    /// `NB` or `LF` — the role asking a 35004/35005; needed when the
    /// deployment plays both.
    #[serde(default, deserialize_with = "super::present_selector")]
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
    let identity = super::correlated_owner(state, request.melo.as_str(), None, Some(parent))
        .await?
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

/// Register the original REQOTE and its market deadline in the same append as the outbound wire.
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
    let location = extract_location(
        body.location_id.as_deref(),
        body.melo_id.as_ref(),
        body.malo_id.as_ref(),
    )?;

    let allowed: &[&str] = match body.pid {
        35001 => &["MSB"],
        35002 => &["LF"],
        _ => &["NB", "LF"],
    };
    let claimed = body.anfragender.as_deref();
    let declared = ROLLE
        .try_with(ToString::to_string)
        .ok()
        .or_else(|| {
            let mut configured = state.configured_marktrollen.iter().filter(|r| {
                crate::party_registry::ahb_rolle(r).is_some_and(|r| allowed.contains(&r))
            });
            let only = configured.next()?;
            configured.next().is_none().then(|| only.clone())
        })
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "the request needs one authenticated requester role".into(),
            )
        })?;
    let role = crate::party_registry::ahb_rolle(&declared)
        .filter(|r| allowed.contains(r) && claimed.is_none_or(|v| v == *r))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "the authenticated Marktrolle does not issue this REQOTE".into(),
            )
        })?;
    let sender = MarktpartnerCode::new(state.own_mp_id(&[&declared], "anfragender")?);
    let document = if let Some(wire) = body.nachricht.as_deref() {
        let msg = edi_energy::parse(wire.as_bytes())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let edi_energy::AnyMessage::Reqote(request) = &msg else {
            return Err(DispatchError::InvalidPayload(
                "nachricht must be a REQOTE".into(),
            ));
        };
        if body.pid == 35004
            && request
                .bgm()
                .is_none_or(|bgm| bgm.document_code != if role == "LF" { "Z82" } else { "Z74" })
        {
            return Err(DispatchError::InvalidPayload("35004 requires the BGM category for the authenticated requester (REQOTE AHB 1.2 ch. 4.4.2, p. 16)".into()));
        }
        let number = super::super::adapters::document_number(&msg).ok_or_else(|| {
            DispatchError::InvalidPayload("the REQOTE needs a BGM document number".into())
        })?;
        number.to_owned()
    } else {
        format!("WRQ{}", uuid::Uuid::new_v4().simple())
    };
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
    let fv = latest_format_version();
    if let Some(takeover) = &body.takeover {
        let sector = match takeover.sector {
            mako_engine::types::Sparte::Strom => crate::party_registry::RoleSparte::Strom,
            mako_engine::types::Sparte::Gas => crate::party_registry::RoleSparte::Gas,
        };
        let own = sender.as_str();
        if state.parties.sparte_of(own) != Some(sector) || body.melo_id.is_none() {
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
                    gmsb: MarktpartnerCode::new(own),
                    incumbent: MarktpartnerCode::new(receiver),
                    melo: MeLo::new(location.as_str()),
                    transfer_date: takeover.transfer_date,
                },
            )
            .await?;
        }
    }
    let prepared = body
        .nachricht
        .as_deref()
        .map(|wire| {
            edi_energy::builders::QuotationDocument::parse(
                wire,
                quotation_profile(edi_energy::MessageType::Reqote, &fv)?,
                body.pid,
                (sender.as_str(), receiver),
                &location,
                None,
                Some(role),
            )
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))
        })
        .transpose()?;
    let offer_pid =
        mako_wim::preisanfrage::quotes_response_pid(body.pid).expect("verified request PID");
    let key = crate::orchestrator::market_reference::price_request_key(
        mako_service::market_reference::Direction::Outbound,
        offer_pid.as_u32(),
        sender.as_str(),
        receiver,
        &document,
    );
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&key)
        .await;
    if let Some(existing) = super::correlated_owner(state, &key, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: existing.process_id,
            malo_id: location,
        });
    }
    let command = PreisanfrageCommand::SendReqote {
        role: mako_engine::marktrolle::Marktrolle::from_code(role)
            .expect("canonical requester role"),
        prepared,
        takeover: body.takeover,
        pid,
        sender,
        receiver: MarktpartnerCode::new(receiver),
        location: location.clone(),
        message_ref: MessageRef::new(document),
    };
    let out = <WimPreisanfrageWorkflow as mako_engine::workflow::Workflow>::handle(
        &Default::default(),
        command.clone(),
    )
    .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &out.outbox)?;
    let process_id = spawn_process::<WimPreisanfrageWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(
            mako_wim::PREISANFRAGE_WORKFLOW_NAME,
            latest_format_version(),
        ),
        command,
        &deadlines,
        &[&key, location.as_str()],
    )
    .await?;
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
    use mako_wim::steuerungsauftrag::{LocationId, SteuerungsauftragState, WORKFLOW_NAME};
    let tx_id = payload["tx_id"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| DispatchError::InvalidPayload("Original transaction ID required".into()))?;
    let identity = decision_identity(state, tx_id, WORKFLOW_NAME, payload).await?;
    let command = if positive {
        let reference_id = payload["reference_id"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(
                    "reference_id must identify the MSB execution record".into(),
                )
            })?;
        let process =
            mako_engine::process::Process::<WimSteuerungsauftragWorkflow, _>::from_identity(
                state.store.clone(),
                identity.clone(),
            );
        if let SteuerungsauftragState::Received(data) =
            process.state_with_snapshot(&state.snapshot_store).await?
            && let (LocationId::Sr(sr), Some(code)) = (&data.location_id, &data.produkt_code)
        {
            let client = state.marktd_client.as_ref().ok_or_else(|| {
                DispatchError::MarktdUnavailable("Contracted products require marktd".into())
            })?;
            let products = client
                .get_konfigurationsprodukte(sr.as_ref())
                .await
                .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
                .ok_or_else(|| {
                    DispatchError::MarktdUnavailable("Unknown SteuerbareRessource".into())
                })?;
            if !products
                .iter()
                .any(|p| p["produktcode"].as_str() == Some(code.as_str()))
            {
                return Err(DispatchError::InvalidPayload(
                    "Product is not contracted for this SteuerbareRessource".into(),
                ));
            }
        }
        SteuerungsauftragCommand::SendEndantwortPositiv {
            reference_id: reference_id.to_owned(),
        }
    } else {
        SteuerungsauftragCommand::SendEndantwortNegativ {
            reason: payload["reason"].as_str().map(str::to_owned),
        }
    };
    dispatch_to_identity::<WimSteuerungsauftragWorkflow, _>(state, identity, &[], move || command)
        .await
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

    let beendet_durch = billing_arrangement_role(
        &state.configured_marktrollen,
        payload
            .get("rolle")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| DispatchError::InvalidPayload("invalid rolle".into()))
            })
            .transpose()?,
    )?;
    // `DTM+203` is Muss (ORDERS AHB 1.1b Kap. 4.14.2, S. 93).
    let ausfuehrungsdatum = process_date_field(payload, "ausfuehrungsdatum")?.ok_or_else(|| {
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
    let role = match beendet_durch {
        BeendigungDurch::Lf => "LF",
        BeendigungDurch::Msb => "MSB",
    };
    let issuer = state.own_mp_id(&[role], "rolle")?;
    let document =
        crate::edifact_renderer::msg_ref_from_uuid(&format!("WIMRA{}", uuid::Uuid::new_v4()));
    let order_key = crate::orchestrator::market_reference::billing_end_key(
        &issuer,
        &counterparty,
        &document,
        &ausfuehrungsdatum,
        beendet_durch.ebd(),
    );
    let domain_cmd = RechnungsabwicklungCommand::SendBeendigung {
        sender: MarktpartnerCode::new(issuer),
        counterparty: MarktpartnerCode::new(counterparty),
        location_id: malo_id.to_string(),
        message_ref: MessageRef::new(document),
        beendet_durch,
        ausfuehrungsdatum,
        grund,
    };
    // The workflow decides the column; the pre-send gate holds the ORDERS to
    // it before anything is written.
    {
        use mako_engine::workflow::Workflow as _;
        let out = WimRechnungsabwicklungWorkflow::handle(&Default::default(), domain_cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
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
        &[malo_id.as_str(), &order_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BillingEndAnswer {
    malo_id: MaloId,
    order: OrderReference,
    antwort_code: String,
    #[serde(default, deserialize_with = "super::present_selector")]
    rolle: Option<String>,
}

fn billing_arrangement_role(
    configured: &[String],
    stated: Option<&str>,
) -> Result<mako_wim::rechnungsabwicklung::BeendigungDurch, DispatchError> {
    use mako_wim::rechnungsabwicklung::BeendigungDurch;
    let invalid = || {
        DispatchError::InvalidPayload(
            "The billing arrangement requires the licensed LF or MSB role.".to_owned(),
        )
    };
    let licensed = super::ROLLE.try_with(|role| role.to_string()).ok();
    if let (Some(stated), Some(licensed)) = (stated, licensed.as_deref())
        && !stated.eq_ignore_ascii_case(licensed)
    {
        return Err(invalid());
    }
    let requested = licensed.as_deref().or(stated);
    let mut matching = [("LF", BeendigungDurch::Lf), ("MSB", BeendigungDurch::Msb)]
        .into_iter()
        .filter(|(role, _)| {
            requested.is_none_or(|r| r.eq_ignore_ascii_case(role))
                && configured.iter().any(|r| r.eq_ignore_ascii_case(role))
        });
    let (_, role) = matching.next().ok_or_else(invalid)?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    Ok(role)
}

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

    let BillingEndAnswer {
        malo_id,
        order,
        antwort_code,
        rolle,
    } = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let (role, beendet_durch) =
        match billing_arrangement_role(&state.configured_marktrollen, rolle.as_deref())? {
            BeendigungDurch::Msb => ("MSB", BeendigungDurch::Lf),
            BeendigungDurch::Lf => ("LF", BeendigungDurch::Msb),
        };
    let answering_party = MarktpartnerCode::new(state.own_mp_id(&[role], "rolle")?);
    if answering_party.as_str() != order.receiver_mp_id.as_ref() || antwort_code.trim().is_empty() {
        return Err(DispatchError::InvalidPayload(
            "supply the addressed receiver and antwort_code".into(),
        ));
    }
    let key = crate::orchestrator::market_reference::received_billing_end_key(
        order.sender_mp_id.as_ref(),
        answering_party.as_str(),
        malo_id.as_ref(),
        &order.document,
    );
    let identity = super::msb_antworten::select_order::<WimRechnungsabwicklungWorkflow>(
        state,
        &order,
        key,
        mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME,
        |current| {
            let mako_wim::rechnungsabwicklung::RechnungsabwicklungState::BeendigungEingegangen(
                data,
            ) = current
            else {
                return None;
            };
            Some((
                17006,
                data.sender.as_str(),
                data.receiver.as_str(),
                &data.dokumentennummer,
            ))
        },
    )
    .await?;
    dispatch_to_identity::<WimRechnungsabwicklungWorkflow, _>(state, identity, &[], move || {
        RechnungsabwicklungCommand::SendAntwort {
            answering_party,
            zustimmung,
            antwort_code: antwort_code.clone(),
            beendet_durch,
            message_ref: MessageRef::new(format!("WIM-RA-RSP-{}", uuid::Uuid::new_v4())),
        }
    })
    .await
}

#[cfg(test)]
mod commercial_reply_tests {
    use super::CommercialReplyBody;

    #[test]
    fn commercial_reply_rejects_null_alongside_a_valid_location() {
        let reply = serde_json::json!({"malo_id":"51238696012", "nachricht":"test"});
        assert!(mako_service::json::from_value::<CommercialReplyBody>(reply.clone()).is_ok());
        for selector in ["melo_id", "location_id", "process_id", "market_reference"] {
            let mut invalid = reply.clone();
            invalid[selector] = serde_json::Value::Null;
            assert!(mako_service::json::from_value::<CommercialReplyBody>(invalid).is_err());
        }
    }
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
