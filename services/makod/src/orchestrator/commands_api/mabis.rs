//! MaBiS billing command wrappers and dispatchers.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;

use mako_mabis::{ListenabgleichCommand, MabisListenabgleichWorkflow};

pub(super) fn cmd_mabis_abrechnung_einleiten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_billing_einleiten(s, p))
}

pub(super) fn cmd_mabis_summenzeitreihe_uebermitteln<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_summenzeitreihe_uebermitteln(s, p))
}

pub(super) fn cmd_mabis_abrechnung_daten_einreichen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_billing_daten_einreichen(s, p))
}

pub(super) fn cmd_mabis_abrechnung_begleichen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_billing_begleichen(s, p))
}

/// Dispatch `mabis.abrechnung.einleiten` — a version of a Summenzeitreihe
/// arrived; open or extend its settlement (BK6-24-174 Anlage 3 Kap. 3.8).
///
/// # Payload fields
///
/// | Field | Required | Description |
/// |-------|----------|-------------|
/// | `zeitreihe` | Yes | `SG10 CAV` DE 7111 code — `Z95`…`ZA6` (see `mako_mabis::zeitreihe_aus_cav`) |
/// | `mabis_zp_id` | Yes | MaBiS-Zählpunkt, 33 characters |
/// | `bilanzierungsmonat` | Yes | `"YYYY-MM"` |
/// | `version` | Yes | Erstellungszeitpunkt, `CCYYMMDDHHMMSSZZZ` (`RFF+AUU`) |
/// | `biko_id` | Yes | BIKO EIC |
/// | `absender_mp_id` | Yes | party that sent the Summenzeitreihe |
/// | `pid` | No | MSCONS PID; defaults to 13003 |
/// | `message_ref` | No | MSCONS message reference |
///
/// # No deadline is registered
///
/// The Prüfmitteilung has **no Frist**: Kap. 9.8.2 Nr. 1 leaves the cell empty
/// and says the receiving party „kann" answer, and Kap. 13.8.2 — which the
/// previous 1-Werktag deadline cited — defines no answer at all; its two rows
/// are the BIKO's own dispatch dates. What bounds a Prüfmitteilung is the
/// clearing window of Tabelle 2, and that is a date range anchored on the
/// Bilanzierungsmonat rather than a countdown from this arrival. The window is
/// derived here so the caller sees it, and a version that arrives after it is
/// refused rather than accepted into a settlement it can no longer change.
pub(super) async fn dispatch_mabis_billing_einleiten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let require = |field: &str| -> Result<String, DispatchError> {
        payload
            .get(field)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DispatchError::InvalidPayload(format!("\"{field}\" is required")))
    };

    let cav = require("zeitreihe")?;
    let (zeitreihe, _ebene) = mako_mabis::zeitreihe_aus_cav(&cav).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "\"zeitreihe\" \"{cav}\" is not an SG10 CAV Summenzeitreihen code \
                 (Z95…ZA6, UTILMD AHB Strom 2.2 Kap. 13.1)"
        ))
    })?;
    let mabis_zp_id = require("mabis_zp_id")?;
    let mabis_zp = mako_mabis::MabisZaehlpunktId::new(&mabis_zp_id)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let bilanzierungsmonat_str = require("bilanzierungsmonat")?;
    let version = mako_mabis::SzrVersion::new(require("version")?)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let biko_id_str = require("biko_id")?;
    let absender_str = require("absender_mp_id")?;
    let message_ref_str = payload
        .get("message_ref")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let pid_code = payload
        .get("pid")
        .and_then(|v| v.as_u64())
        .map_or(mako_mabis::SUMMENZEITREIHE_PID, |n| {
            u32::try_from(n).unwrap_or(u32::MAX)
        });
    if !mako_mabis::ist_zeitreihen_pid(pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "pid {pid_code} carries no MaBiS Summenzeitreihe"
        )));
    }
    let pid = Pruefidentifikator::new(pid_code).map_err(DispatchError::InvalidPayload)?;

    // ── Which phase the arrival falls in (Tabelle 2, Kap. 3.10) ──────────────
    //
    // This is what decides the Datenstatus the BIKO will assign, so it is
    // derived from the calendar rather than taken from the payload.
    let monat = parse_bilanzierungsmonat(&bilanzierungsmonat_str)?;
    let heute = mako_fristen::heute();
    let phase = monat.phase(zeitreihe, heute);
    if !phase.nimmt_versionen_an() {
        return Err(DispatchError::InvalidPayload(format!(
            "das Abrechnungsfenster für {zeitreihe} im Bilanzierungsmonat \
             {bilanzierungsmonat_str} nimmt am {heute} keine Version mehr an (Phase {phase:?}, \
             BK6-24-174 Anlage 3 Kap. 3.10)"
        )));
    }

    // Business key: one settlement per MaBiS-Zählpunkt and Bilanzierungsmonat.
    let business_key = format!("{mabis_zp_id}|{bilanzierungsmonat_str}");

    let domain_cmd = BillingCommand::ReceiveSummenzeitreihe {
        pid,
        zeitreihe,
        mabis_zp,
        bilanzierungsmonat: BillingPeriod::new(bilanzierungsmonat_str.clone()),
        version,
        im_erstaufschlag: phase.ist_erstaufschlag(),
        clearing_ende: monat.clearing_ende(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Bka),
        kbka_clearing_ende: monat
            .clearing_ende(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Kbka),
        absender: MarktpartnerCode::new(absender_str),
        biko_id: BikoId::new(biko_id_str),
        message_ref: MessageRef::new(message_ref_str),
    };

    // A settlement accumulates versions, so a second one **resumes** the
    // existing process rather than being refused as a duplicate — the whole
    // point of the Clearingphase is that more versions arrive.
    let existing = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &business_key)
        .await
        .map_err(|e| {
            DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string()))
        })?;
    if existing
        .iter()
        .any(|id| id.workflow_id.name.as_ref() == "mabis-billing")
    {
        return dispatch_to_process::<MabisBillingWorkflow, _>(
            state,
            &business_key,
            "mabis-billing",
            move || domain_cmd,
        )
        .await;
    }

    // ── Spawn the settlement ─────────────────────────────────────────────────
    let workflow_id = WorkflowId::new("mabis-billing", latest_format_version());
    let process_id = spawn_process::<MabisBillingWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[],
        &[business_key.as_str()],
    )
    .await
    .map_err(|e| {
        tracing::error!(
            business_key = %business_key,
            error        = %e,
            "MaBiS billing: spawn failed",
        );
        DispatchError::Engine(e)
    })?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Parse a `"YYYY-MM"` Bilanzierungsmonat into its Fristenkalender.
fn parse_bilanzierungsmonat(s: &str) -> Result<mako_mabis::Bilanzierungsmonat, DispatchError> {
    let invalid = || {
        DispatchError::InvalidPayload(format!("\"bilanzierungsmonat\" \"{s}\" is not \"YYYY-MM\""))
    };
    let (y, m) = s.split_once('-').ok_or_else(invalid)?;
    let year: i32 = y.parse().map_err(|_| invalid())?;
    let month: u8 = m.parse().map_err(|_| invalid())?;
    let month = time::Month::try_from(month).map_err(|_| invalid())?;
    let letzter = time::util::days_in_month(month, year);
    let ende = time::Date::from_calendar_date(year, month, letzter).map_err(|_| invalid())?;
    Ok(mako_mabis::Bilanzierungsmonat::new(ende))
}

/// The `UNH` DE 0062 reference a Summenzeitreihe filed under `process_id` goes
/// out with.
fn summenzeitreihe_message_ref(process_id: ProcessId) -> String {
    crate::orchestrator::edifact_renderer::msg_ref_from_uuid(&process_id.to_string())
}

/// The reference of the message `command` filed under `process_id`, when that
/// is fixed at acceptance.
///
/// `netzbilanzd` records it on the acked series: the BIKO's Datenstatus and
/// Prüfmitteilung name the Summenzeitreihe they answer by it, so a series acked
/// without it cannot be matched to its answer.
pub(super) fn filed_message_ref(command: &str, process_id: ProcessId) -> Option<String> {
    (command == mako_markt::commands::MABIS_SUMMENZEITREIHE_UEBERMITTELN)
        .then(|| summenzeitreihe_message_ref(process_id))
}

/// Dispatch `mabis.summenzeitreihe.uebermitteln` — NB or ÜNB sends a
/// Summenzeitreihe it forms as MSCONS Prüfidentifikator 13003; the BK-SZR
/// (Kategorie A) is the NB's, the BG-SZR the ÜNB's (MaBiS Tabelle 1, S. 8).
///
/// This is the outbound half of MaBiS, distinct from `mabis.abrechnung.*`, which
/// models the BKV receiving an Abrechnungssummenzeitreihe and answering with a
/// Prüfmitteilung.
///
/// The filed version and the outbox entry share one commit. A BIKO reply can then resolve ZG-T11
/// (point, month and version) for the original pair of market participants.
///
/// # Payload fields
///
/// | Field | Required | Description |
/// |-------|----------|-------------|
/// | `mabis_zp_id` | Yes | MaBiS-Zählpunkt — SG6 `LOC+172` Meldepunkt (33-char Zählpunktbezeichnung) |
/// | `bilanzierungsgebiet_id` | Yes | Bilanzierungsgebiet EIC — the filing's key; the 13003 column carries no `LOC+107` |
/// | `obis_code` | Yes | `SG9 PIA+5+<OBIS>:SRW` — the Summenzeitreihe's OBIS-Kennzahl (MSCONS AHB 3.2 Kap. 8.3.1, Muss) |
/// | `balancing_period` | Yes | Bilanzierungsmonat, `CCYYMM` |
/// | `series` | Yes | Series CAV (e.g. `Z97` for the BK-SZR Kategorie A) |
/// | `version` | Yes | Versionsangabe, `CCYYMMDDHHMMSSZZZ`, ascending per Kap. 3.8.2 |
/// | `receiver_mp_id` | Yes | BIKO code |
/// | `sender_mp_id` | No | defaults to this operator's MP-ID |
/// | `pruefidentifikator` | No | when stated, must be `13003` |
/// | `intervals` | Yes | one entry per settlement slot: `from`, `to`, `quantity_kwh` |
///
/// # Why the Prüfidentifikator is checked rather than assumed
///
/// The filer and this renderer agree on these payload keys by convention alone.
/// `netzbilanzd` states the Prüfidentifikator it believes it is filing under, and
/// a mismatch is refused here: a filer wired to the wrong command would otherwise
/// have its Zeitreihe rendered as a 13003 Summenzeitreihe whatever it meant to
/// send, and the BIKO would settle a Bilanzkreis from it.
pub(super) async fn dispatch_mabis_summenzeitreihe_uebermitteln(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::{
        envelope::Richtung, event_store::CorrelationEntry, process::Process,
        workflow::Workflow as _,
    };

    let require = |field: &str| -> Result<String, DispatchError> {
        payload
            .get(field)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DispatchError::InvalidPayload(format!("\"{field}\" is required")))
    };

    // The MaBiS-Zählpunkt is the `SG6 LOC+172` Meldepunkt; the
    // Bilanzierungsgebiet keys the filing. Both are required so neither can
    // silently stand in for the other.
    let mabis_zp_id = require("mabis_zp_id")?;
    let bilanzierungsgebiet_id = require("bilanzierungsgebiet_id")?;
    if mabis_zp_id == bilanzierungsgebiet_id {
        return Err(DispatchError::InvalidPayload(
            "\"mabis_zp_id\" and \"bilanzierungsgebiet_id\" identify different things \
             (SG6 LOC+172 vs LOC+107) and must differ"
                .into(),
        ));
    }
    let balancing_period = require("balancing_period")?;
    let version = require("version")?;
    let receiver_mp_id = require("receiver_mp_id")?;
    // `SG9 PIA+5+<OBIS>:SRW` is Muss (MSCONS AHB 3.2 Kap. 8.3.1, S. 96): the
    // OBIS-Kennzahl names the series, and nothing here can derive it.
    let obis_code = require("obis_code")?;

    // An empty Summenzeitreihe would settle a Bilanzierungsgebiet at zero. The
    // BIKO cannot distinguish that from a territory that genuinely drew nothing.
    let intervals: Vec<mako_engine::payload::MsconsInterval> = payload
        .get("intervals")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| DispatchError::InvalidPayload(format!("\"intervals\": {e}")))?
        .filter(|a: &Vec<_>| !a.is_empty())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "\"intervals\" must contain at least one settlement slot".into(),
            )
        })?;

    let (zeitreihe, _) = mako_mabis::zeitreihe_aus_cav(&require("series")?).ok_or_else(|| {
        DispatchError::InvalidPayload("series must identify a MaBiS summation series".into())
    })?;
    let role = match zeitreihe.verantwortlich() {
        mako_mabis::Rolle::Nb => "NB",
        mako_mabis::Rolle::Uenb => "UNB",
        _ => {
            return Err(DispatchError::InvalidPayload(
                "this series is not issued by an NB or ÜNB".into(),
            ));
        }
    };
    let sender_mp_id =
        super::geschaeftsdatenanfrage::issuing_party(state, &[role], None)?.to_owned();
    if payload
        .get("sender_mp_id")
        .and_then(|v| v.as_str())
        .is_some_and(|id| id != sender_mp_id)
    {
        return Err(DispatchError::InvalidPayload(
            "sender_mp_id differs from the issuing party".into(),
        ));
    }
    if balancing_period.len() != 6 || !balancing_period.bytes().all(|c| c.is_ascii_digit()) {
        return Err(DispatchError::InvalidPayload(
            "balancing_period must be CCYYMM".into(),
        ));
    }
    let month = parse_bilanzierungsmonat(&format!(
        "{}-{}",
        &balancing_period[..4],
        &balancing_period[4..]
    ))?;
    const SUMMENZEITREIHE_PID: u32 = 13_003;
    if let Some(stated) = payload.get("pruefidentifikator").and_then(|v| v.as_u64())
        && stated != u64::from(SUMMENZEITREIHE_PID)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "\"pruefidentifikator\" is {stated}, but this command renders MSCONS \
             {SUMMENZEITREIHE_PID} (Übertragung Summenzeitreihe, MSCONS AHB 3.2 Kap. 8.3.1)"
        )));
    }

    let key = mako_mabis::bilanzkreisabrechnung::series_reply_key(
        Richtung::Ausgang,
        &receiver_mp_id,
        &sender_mp_id,
        &mabis_zp_id,
        &balancing_period,
        &version,
    );
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    if let Some(known) = super::correlated_owner(state, &key, Some("mabis-billing"), None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let fv = latest_format_version();
    let process = Process::<MabisBillingWorkflow, _>::new(
        state.store.clone(),
        state.tenant_id,
        WorkflowId::new("mabis-billing", fv.clone()),
    )
    .with_rolle(Some(role.into()));
    let process_id = process.process_id();
    let command = BillingCommand::FileSummenzeitreihe {
        zeitreihe,
        im_erstaufschlag: month
            .phase(zeitreihe, mako_fristen::heute())
            .ist_erstaufschlag(),
        payload: Box::new(mako_engine::payload::MsconsPayload {
            pid: Some(SUMMENZEITREIHE_PID),
            sender_mp_id: Some(sender_mp_id),
            receiver_mp_id: Some(receiver_mp_id),
            mabis_zp_id: Some(mabis_zp_id),
            balancing_period: Some(balancing_period),
            version: Some(version),
            obis_code: Some(obis_code),
            intervals,
            message_ref: Some(summenzeitreihe_message_ref(process_id)),
            ..Default::default()
        }),
    };
    let planned = MabisBillingWorkflow::handle(&Default::default(), command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &planned.outbox)?;
    let correlation = CorrelationEntry {
        tenant_id: state.tenant_id,
        tag: key,
        process_id,
        identity: process.identity(),
    };
    process
        .run(command, befehls_optionen()?.correlations(&[correlation]))
        .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Send a reviewed Prüfmitteilung for the received MSCONS it addresses.
pub(super) async fn dispatch_mabis_billing_daten_einreichen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use edi_energy::EdiEnergyMessage as _;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Assessment {
        message: String,
    }
    let body: Assessment = serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Iftsta,
        edi_energy::ReleaseTrack::Short,
    )?;
    let bad = |s: &str| DispatchError::InvalidPayload(s.into());
    let roles: &[&str] = match pid.as_u32() {
        21_000 => &["LF"],
        21_001 => &["NB"],
        21_005 => &["BKV", "NB"],
        _ => return Err(bad("expected IFTSTA 21000, 21001 or 21005")),
    };
    let (sender, recipient) = crate::adapters::message_parties(&msg)
        .ok_or_else(|| bad("expected one sender and recipient"))?;
    let mut serving = roles
        .iter()
        .copied()
        .filter(|r| state.parties.mp_id_for_role(r) == Some(sender));
    let role = serving
        .next()
        .ok_or_else(|| bad("the local party must be authorised to assess the series"))?;
    if serving.next().is_some() {
        return Err(bad("the issuing role is ambiguous"));
    }
    let status = crate::adapters::series_status(&msg, pid.as_u32())
        .ok_or_else(|| bad("the assessment must identify one series version and decision"))?;
    let assessment = status
        .assessment(Pruefidentifikator::new(pid.as_u32()).map_err(DispatchError::InvalidPayload)?);
    let key = mako_mabis::bilanzkreisabrechnung::series_reply_key(
        mako_engine::envelope::Richtung::Eingang,
        recipient,
        sender,
        status.point,
        status.month,
        status.version.as_str(),
    );
    let axis =
        crate::ingest_dispatcher::activation_series(&state.store, state.tenant_id, status.point)
            .await?;
    let wire = mako_engine::payload::InvoicPayload {
        sender: sender.to_owned(),
        receiver: recipient.to_owned(),
        nachricht: body.message,
    };
    let message_ref = MessageRef::new(msg.message_ref());
    dispatch_to_process::<MabisBillingWorkflow, _>(state, &key, "mabis-billing", move || {
        BillingCommand::AssessVersion {
            role: role.to_owned(),
            axis,
            assessment: Box::new(assessment),
            wire: Some(Box::new(wire)),
            message_ref,
        }
    })
    .await
}

/// Dispatch `mabis.abrechnung.begleichen` — close the clearing window.
///
/// The Datenstatus itself is **not** set here: it is assigned exclusively by the
/// BIKO (Kap. 3.8.3) and arrives as IFTSTA 21003 or 21004. This command marks the
/// settlement closed once the clearing window of Tabelle 2 has lapsed, after
/// which no further version can change it.
///
/// # Payload fields
///
/// | Field | Required | Description |
/// |-------|----------|-------------|
/// | `mabis_zp_id` | Yes | MaBiS-Zählpunkt (same as used in `einleiten`) |
/// | `bilanzierungsmonat` | Yes | `"YYYY-MM"` (same as used in `einleiten`) |
/// | `lauf` | No | `"bka"` (default) or `"kbka"` |
pub(super) async fn dispatch_mabis_billing_begleichen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let require = |field: &str| -> Result<String, DispatchError> {
        payload
            .get(field)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DispatchError::InvalidPayload(format!("\"{field}\" is required")))
    };
    let mabis_zp_id = require("mabis_zp_id")?;
    let bilanzierungsmonat = require("bilanzierungsmonat")?;
    let business_key = format!("{mabis_zp_id}|{bilanzierungsmonat}");

    let lauf = match payload
        .get("lauf")
        .and_then(|v| v.as_str())
        .unwrap_or("bka")
    {
        "bka" => mako_mabis::Abrechnungslauf::Bka,
        "kbka" => mako_mabis::Abrechnungslauf::Kbka,
        other => {
            return Err(DispatchError::InvalidPayload(format!(
                "unknown lauf \"{other}\"; valid: bka, kbka"
            )));
        }
    };

    dispatch_to_process::<MabisBillingWorkflow, _>(
        state,
        &business_key,
        "mabis-billing",
        move || BillingCommand::CloseClearing { lauf },
    )
    .await
}

// ── MaBiS Listenabgleich — the two reply legs ─────────────────────────────────

pub(super) fn cmd_mabis_liste_korrigieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_liste_korrigieren(s, p))
}

pub(super) fn cmd_mabis_liste_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_liste_ablehnen(s, p))
}

/// The received list is identified by its family, issuer, local recipient and Listennummer.
fn received_list_address(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<(String, String), DispatchError> {
    let pid = payload
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok());
    let family = pid
        .and_then(mako_mabis::listenabgleich::familie_for)
        .ok_or_else(|| DispatchError::InvalidPayload("the original list pid is required".into()))?;
    let field = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| DispatchError::InvalidPayload(format!("{key} is required")))
    };
    let issuer = field("sender_mp_id")?;
    let number = field("listennummer")?;
    let role = family.empfaenger_rolle;
    if ROLLE
        .try_with(|r| crate::party_registry::ahb_rolle(r) != Some(role))
        .unwrap_or(false)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "the {role} answers list {}",
            family.liste
        )));
    }
    let recipient = super::geschaeftsdatenanfrage::issuing_party(state, &[role], None)?;
    let mut roles = family.sender_rollen();
    let sender_role = match payload.get("sender_rolle") {
        Some(value) => value
            .as_str()
            .and_then(|r| family.sender_rollen().find(|allowed| *allowed == r)),
        None => roles.next().filter(|_| roles.next().is_none()),
    }
    .ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "sender_rolle must identify who issued {} ({})",
            family.liste,
            family.sender_rollen().collect::<Vec<_>>().join(" or ")
        ))
    })?;
    Ok((
        mako_mabis::listenabgleich::received_list_key(family.liste, issuer, recipient, number),
        sender_role.to_owned(),
    ))
}

/// How the answered list was ordered — the second half of the tree selection
/// (EBD 4.3 publishes one tree per Einzelanforderung and per gültige
/// Abonnierung). Absent is passed on as unknown, and the workflow refuses it
/// wherever the family has two trees; a spelling it does not know is refused
/// here.
fn liste_anforderungsart(
    payload: &serde_json::Value,
) -> Result<Option<mako_mabis::listenabgleich::Anforderungsart>, DispatchError> {
    match payload.get("anforderungsart").and_then(|v| v.as_str()) {
        None => Ok(None),
        Some(raw) => mako_mabis::listenabgleich::Anforderungsart::parse(raw)
            .map(Some)
            .ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "\"anforderungsart\" \"{raw}\" is neither einzelanforderung nor abonnement"
                ))
            }),
    }
}

/// Dispatch `mabis.liste.korrigieren` — the **Korrekturliste** leg of a MaBiS
/// Clearingliste (BK6-24-174 Anlage 3, Clearingverfahren).
///
/// # Payload fields
///
/// | Field | Required | Description |
/// |-------|----------|-------------|
/// | `pid`, `sender_mp_id`, `listennummer` | Yes | the original list |
/// | `sender_rolle` | For 55065 | `"NB"` or `"ÜNB"` — selects the Entscheidungsbaum |
/// | `anforderungsart` | Yes, but for the DZÜ-Liste | `einzelanforderung` / `abonnement` — selects it with the role |
/// | `positionen` | No | disputed positions; absent or empty completes the local assessment |
///
/// A correction to an existing position can carry its original `referenz_vorgangsnummer`.
pub(super) async fn dispatch_mabis_liste_korrigieren(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_mabis::listenabgleich::Korrekturposition;

    let (business_key, sender_rolle) = received_list_address(state, payload)?;
    let anforderungsart = liste_anforderungsart(payload)?;

    let positionen = payload
        .get("positionen")
        .map(<Vec<Korrekturposition> as serde::Deserialize>::deserialize)
        .transpose()
        .map_err(|err| DispatchError::InvalidPayload(format!("invalid positionen: {err}")))?
        .unwrap_or_default();

    let cmd = ListenabgleichCommand::SendKorrektur {
        sender_rolle,
        anforderungsart,
        positionen,
    };
    dispatch_list_answer(state, &business_key, cmd).await
}

async fn dispatch_list_answer(
    state: &CommandsApiState,
    business_key: &str,
    cmd: ListenabgleichCommand,
) -> Result<DispatchOutcome, DispatchError> {
    dispatch_to_process_in_version::<MabisListenabgleichWorkflow, _>(
        state,
        business_key,
        "mabis-listenabgleich",
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let outcome = MabisListenabgleichWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &outcome.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// Dispatch `mabis.liste.ablehnen` — refuse the **whole list** and demand a new
/// one (`Cluster::AblehnungDerGesamtenListe`).
///
/// # Payload fields
///
/// | Field | Required | Description |
/// |-------|----------|-------------|
/// | `pid`, `sender_mp_id`, `listennummer` | Yes | the original list |
/// | `sender_rolle` | For 55065 | `"NB"` or `"ÜNB"` — selects the Entscheidungsbaum |
/// | `anforderungsart` | Yes, but for the DZÜ-Liste | `einzelanforderung` / `abonnement` — selects it with the role |
/// | `abonnement_bestellt` | No | „Wurde das Abonnement bestellt?" |
/// | `zeitraum_plausibel` | No | „Ist der Zeitraum plausibel?" |
/// | `mabis_zp_passt` | No | „Entspricht der MaBiS-ZP dem angefragten?" |
/// | `version_zugelassen` | No | „Ist die Version zugelassen?" |
/// | `innerhalb_clearingphase` | No | „Eingang innerhalb der Clearingphase DZÜ?" (`E_0070`) |
///
/// Each fact is a **tri-state**: `true` passes the Prüfschritt, `false` refuses
/// the list on it, and *absent* means the caller cannot answer it — which the
/// tree escalates rather than guessing, because a guess here refuses a list the
/// receiver could have reconciled. The tree also decides: a request to refuse a
/// list whose whole-list Prüfschritte all pass is rejected, since what that list
/// is owed is a Korrekturliste.
pub(super) async fn dispatch_mabis_liste_ablehnen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let (business_key, sender_rolle) = received_list_address(state, payload)?;
    let anforderungsart = liste_anforderungsart(payload)?;
    let fact = |name: &str| payload.get(name).and_then(serde_json::Value::as_bool);

    let (abonnement_bestellt, zeitraum_plausibel) =
        (fact("abonnement_bestellt"), fact("zeitraum_plausibel"));
    let (mabis_zp_passt, version_zugelassen) = (fact("mabis_zp_passt"), fact("version_zugelassen"));
    let innerhalb_clearingphase = fact("innerhalb_clearingphase");

    dispatch_list_answer(
        state,
        &business_key,
        ListenabgleichCommand::SendGesamtAblehnung {
            sender_rolle,
            anforderungsart,
            abonnement_bestellt,
            zeitraum_plausibel,
            mabis_zp_passt,
            version_zugelassen,
            innerhalb_clearingphase,
        },
    )
    .await
}

pub(super) fn cmd_mabis_aggregation_order<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(send_aggregation_order(state, payload))
}

/// File the BKV's 17207 under the ORDERS BGM and addressed ÜNB (ORDRSP AHB 1.1b ch. 5, pp. 67–68).
async fn send_aggregation_order(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_mabis::anforderung::{AbonnementVorgang, AnforderungAngaben, AnforderungKind};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        document: String,
        receiver_mp_id: String,
        operation: String,
        effective_date: String,
        bilanzkreis: String,
    }
    let body: Request = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let vorgang = match body.operation.as_str() {
        "start" => AbonnementVorgang::Bestellung,
        "end" => AbonnementVorgang::Abbestellung,
        _ => {
            return Err(DispatchError::InvalidPayload(
                "operation must be start or end".into(),
            ));
        }
    };
    issue_order(
        state,
        AnforderungKind::BkSzrAggregationsebene,
        vorgang,
        body.document,
        body.receiver_mp_id,
        AnforderungAngaben {
            ausfuehrungsdatum: Some(body.effective_date),
            bilanzkreis: Some(body.bilanzkreis),
            ..Default::default()
        },
    )
    .await
}

pub(super) fn cmd_mabis_list_order<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        use mako_mabis::anforderung::{
            AbonnementVorgang as V, AnforderungAngaben, AnforderungKind,
        };
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            pid: u32,
            document: String,
            receiver_mp_id: String,
            operation: String,
            details: AnforderungAngaben,
        }
        let body: Request = mako_service::json::from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let kind = AnforderungKind::from_pid(body.pid)
            .filter(|k| k.list_pid().is_some())
            .ok_or_else(|| {
                DispatchError::InvalidPayload(
                    "expected an ORDERS PID for an addressed MaBiS list".into(),
                )
            })?;
        let target_roles = kind.target_roles();
        let valid_role = match body.details.list_issuer_role.as_deref() {
            Some(role) => target_roles.contains(&role),
            None => target_roles.len() == 1,
        };
        if !valid_role {
            return Err(DispatchError::InvalidPayload(format!(
                "details.list_issuer_role must identify the addressed {}",
                target_roles.join(" or ")
            )));
        }
        if body.details.regelzone.is_some()
            && (body.pid != 17203 || body.details.list_issuer_role.as_deref() != Some("ÜNB"))
        {
            return Err(DispatchError::InvalidPayload(
                "LOC+231 requires a BKV order to the ÜNB".into(),
            ));
        }
        let mode = match body.operation.as_str() {
            "once" => V::OhneAbo,
            "start" if kind.supports_abonnement() => V::Bestellung,
            "end" if kind.supports_abonnement() => V::Abbestellung,
            _ => {
                return Err(DispatchError::InvalidPayload(
                    "invalid operation for this list order".into(),
                ));
            }
        };
        // A stored qualifier must actually appear in the rendered ORDERS (AHB 1.1b ch. 5.1–5.4).
        let details = &body.details;
        let once = mode == V::OhneAbo;
        let circle = body.pid == 17203;
        for (field, present, allowed) in [
            ("zeitintervall", details.zeitintervall.is_some(), once),
            (
                "ausfuehrungsdatum",
                details.ausfuehrungsdatum.is_some(),
                !once,
            ),
            ("version", details.version.is_some(), once && !circle),
            ("meldepunkt", details.meldepunkt.is_some(), !circle),
            ("bilanzkreis", details.bilanzkreis.is_some(), circle),
            (
                "bilanzierungsgebiet",
                details.bilanzierungsgebiet.is_some(),
                circle && once,
            ),
            ("regelzone", details.regelzone.is_some(), circle && once),
            ("profilgruppe", details.profilgruppe.is_some(), false),
        ] {
            if present && !allowed {
                return Err(DispatchError::InvalidPayload(format!(
                    "ORDERS {} {} does not carry details.{field}",
                    body.pid, body.operation
                )));
            }
        }
        issue_order(
            state,
            kind,
            mode,
            body.document,
            body.receiver_mp_id,
            body.details,
        )
        .await
    })
}

async fn issue_order(
    state: &CommandsApiState,
    kind: mako_mabis::AnforderungKind,
    vorgang: mako_mabis::AbonnementVorgang,
    document: String,
    receiver: String,
    angaben: mako_mabis::anforderung::AnforderungAngaben,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_mabis::anforderung::{
        AnforderungCommand, MabisAnforderungWorkflow, OrderAddress, WORKFLOW_NAME,
    };
    let original = OrderAddress {
        requester: MarktpartnerCode::new(super::geschaeftsdatenanfrage::issuing_party(
            state,
            &[if kind.requester_role() == "ÜNB" {
                "UNB"
            } else {
                kind.requester_role()
            }],
            None,
        )?),
        respondent: MarktpartnerCode::new(receiver),
        document,
    };
    if original.document.trim().is_empty()
        || edi_energy::AgencyCode::for_mp_id(original.respondent.as_str()).is_none()
    {
        return Err(DispatchError::InvalidPayload(
            "document and the recipient’s MP-ID are required".into(),
        ));
    }
    let key = original.key();
    let locks = crate::ingest_dispatcher::business_key_locks();
    let _guard = locks.acquire(&key).await;
    if let Some(known) = super::correlated_owner(state, &key, Some(WORKFLOW_NAME), None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let subscription_key = (vorgang.imd(kind) != "Z03")
        .then(|| {
            original.subscription_key(mako_engine::envelope::Richtung::Ausgang, kind, &angaben)
        })
        .flatten();
    let mut keys = vec![key.as_str()];
    keys.extend(subscription_key.as_deref());
    let command = AnforderungCommand::SendAnforderung {
        kind,
        vorgang,
        message_ref: MessageRef::new(crate::edifact_renderer::msg_ref_from_uuid(
            &uuid::Uuid::new_v4().to_string(),
        )),
        document: original.document,
        sender: original.requester,
        receiver: original.respondent,
        angaben,
    };
    let planned = <MabisAnforderungWorkflow as mako_engine::workflow::Workflow>::handle(
        &Default::default(),
        command.clone(),
    )
    .map_err(|e| DispatchError::Engine(e.into()))?;
    let fv = latest_format_version();
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &planned.outbox)?;
    let process_id = spawn_process::<MabisAnforderungWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, fv),
        command,
        &[],
        &keys,
    )
    .await
    .map_err(DispatchError::Engine)?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_mabis_liste_senden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_mabis_liste_senden(s, p))
}

/// Issue a `MaBiS` list under the authorized distributor's role.
pub(super) async fn dispatch_mabis_liste_senden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let require = |field: &str| -> Result<String, DispatchError> {
        payload
            .get(field)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DispatchError::InvalidPayload(format!("\"{field}\" is required")))
    };
    let pid_code = payload
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| DispatchError::InvalidPayload("a list PID is required".into()))?;
    let family = mako_mabis::listenabgleich::familie_for(pid_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!("{pid_code} is not a MaBiS list PID"))
    })?;
    let role = |r: &str| crate::party_registry::ahb_rolle(r).filter(|r| family.baeume(r).is_some());
    let sender_role = ROLLE
        .try_with(|r| role(r))
        .unwrap_or_else(|_| {
            let mut roles = state.configured_marktrollen.iter().filter_map(|r| role(r));
            let first = roles.next()?;
            roles.all(|r| r == first).then_some(first)
        })
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "the issuing Marktrolle cannot distribute {pid_code}"
            ))
        })?;
    let pid = Pruefidentifikator::new(pid_code).map_err(DispatchError::InvalidPayload)?;
    let anforderungsart = liste_anforderungsart(payload)?;
    let anfrage_referenz = payload
        .get("anfrage_referenz")
        .map(|_| require("anfrage_referenz"))
        .transpose()?;
    let listennummer = require("listennummer")?;
    let mitglieder: Vec<mako_engine::payload::ListenMitglied> = serde_json::from_value(
        payload
            .get("mitglieder")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    )
    .map_err(|e| DispatchError::InvalidPayload(format!("\"mitglieder\": {e}")))?;
    let monat = require("bilanzierungsmonat")?;
    parse_bilanzierungsmonat(&monat)?;

    let party_role = if sender_role == "ÜNB" {
        "UNB"
    } else {
        sender_role
    };
    let sender = MarktpartnerCode::new(super::geschaeftsdatenanfrage::issuing_party(
        state,
        &[party_role],
        None,
    )?);
    let receiver = MarktpartnerCode::new(require("receiver_mp_id")?);
    let business_key = mako_mabis::listenabgleich::liste_key(
        pid_code,
        sender.as_str(),
        receiver.as_str(),
        &listennummer,
    );
    let occupancy = find_occupying_process::<MabisListenabgleichWorkflow>(
        state,
        &business_key,
        mako_mabis::LISTENABGLEICH_WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: business_key,
        });
    }

    let address = anfrage_referenz
        .as_ref()
        .map(|number| mako_mabis::anforderung::OrderAddress {
            requester: receiver.clone(),
            respondent: sender.clone(),
            document: number.clone(),
        });
    let command = ListenabgleichCommand::SendListe {
        pid,
        sender_rolle: sender_role.to_owned(),
        anforderungsart,
        anfrage_referenz,
        sender,
        receiver,
        billing_period: BillingPeriod::new(monat),
        listennummer,
        mabis_zaehlpunkt: require("mabis_zp_id")?,
        zeitreihen_version: require("zeitreihen_version")?,
        positionen: mitglieder,
    };
    // The workflow is pure: its `handle` on a fresh process yields the list
    // the spawn writes, and a list the pre-send AHB gate would dead-letter is
    // refused here, naming what the record lacks.
    let geplant = <MabisListenabgleichWorkflow as mako_engine::workflow::Workflow>::handle(
        &mako_mabis::ListenabgleichState::New,
        command.clone(),
    )
    .map_err(|e| DispatchError::Engine(e.into()))?;
    let fv = latest_format_version();
    if super::probe::halt(&fv, &geplant.outbox) {
        return Err(DispatchError::Geprobt);
    }
    let mut rendered = Vec::new();
    super::eog_stammdaten::inspect_gate(state, &fv, &geplant.outbox, |_, check| {
        rendered.clone_from(&check.bytes)
    })?;
    if let Some(address) = address {
        let message = edi_energy::parse(&rendered)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let verified = crate::ingest_dispatcher::match_list_order(
            &state.store,
            state.tenant_id,
            &address,
            mako_engine::envelope::Richtung::Eingang,
            pid_code,
            sender_role,
            &message,
        )
        .await?;
        if verified.is_none() || verified.map(|order| order.mode) != anforderungsart {
            return Err(DispatchError::InvalidPayload(
                "the list does not match the addressed order, period, scope and subscription mode"
                    .into(),
            ));
        }
    }
    let process_id = spawn_process::<MabisListenabgleichWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(
            mako_mabis::LISTENABGLEICH_WORKFLOW_NAME,
            latest_format_version(),
        ),
        command,
        &[],
        &[business_key.as_str()],
    )
    .await
    .map_err(DispatchError::Engine)?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_mabis_zp_request<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(send_zp_request(state, payload))
}

/// Queue the reviewed UTILMD and index the transaction number that is on the wire.
async fn send_zp_request(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_mabis::{
        MabisZpLifecycleWorkflow, ZpLifecycleCommand, ZpSerie, zp_lifecycle::WORKFLOW_NAME,
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
        series: ZpSerie,
    }
    let body: Request = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let invalid = |msg: &str| DispatchError::InvalidPayload(msg.into());
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Utilmd,
        edi_energy::ReleaseTrack::Strom,
    )?;
    let fv = latest_format_version();
    let ZpLifecycleCommand::ReceiveAnfrage {
        original,
        serie,
        vorgang,
        mabis_zp_id,
        sender,
        receiver,
        billing_period,
        document_date,
        message_ref,
        ..
    } = crate::adapters::mabis_zp_lifecycle_registry(Some(body.series)).dispatch(&msg, &fv)?
    else {
        return Err(invalid("expected a MaBiS-ZP request"));
    };
    if (serie != body.series
        && !matches!(
            (serie, body.series),
            (ZpSerie::NetzzeitreiheBiko, ZpSerie::NetzzeitreiheNachbarNb)
        ))
        || mako_mabis::zp_lifecycle::familie_for(body.series, vorgang)
            .is_none_or(|f| f.anfrage != pid.as_u32() || f.antwort.is_none())
    {
        return Err(invalid("the stated series has no response to this request"));
    }
    let role = match body.series {
        ZpSerie::Bilanzierungsgebietssummenzeitreihe
        | ZpSerie::BilanzkreissummenzeitreiheUenb
        | ZpSerie::Deltazeitreihenuebertrag => "UNB",
        _ => "NB",
    };
    if super::geschaeftsdatenanfrage::issuing_party(state, &[role], None)? != sender.as_str() {
        return Err(invalid("the UTILMD must name the configured issuer"));
    }
    let key = serde_json::to_string(&(
        "mabis-issued-zp",
        sender.as_str(),
        receiver.as_str(),
        &original.transaction,
    ))
    .expect("strings serialize");
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    if let Some(known) = super::correlated_owner(state, &key, Some(WORKFLOW_NAME), None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let point = mako_mabis::MabisZaehlpunktId::new(&mabis_zp_id)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let command = ZpLifecycleCommand::SendAnfrage {
        original,
        reviewed_message: Some(body.message),
        serie: body.series,
        vorgang,
        mabis_zp_id: point,
        sender,
        empfaenger: receiver,
        billing_period,
        document_date,
        message_ref,
    };
    let process_id = spawn_process::<MabisZpLifecycleWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, fv),
        command,
        &[],
        &[&key, &mabis_zp_id],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_mabis_profile_issue<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_profile(state, payload))
}

/// Issue one reviewed MSCONS to the LF and index its BGM with the outbox.
async fn issue_profile(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_mabis::{
        MabisProfilWorkflow, PROFIL_WORKFLOW_NAME, ProfilCommand, ProfilData, Profilart,
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
    }
    let body: Request = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Mscons,
        edi_energy::ReleaseTrack::Short,
    )?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let art = Profilart::from_pid(pid.as_u32())
        .ok_or_else(|| invalid("expected MSCONS 13010, 13011 or 13012"))?;
    let (issuer, lf) = crate::adapters::message_parties(&msg)
        .ok_or_else(|| invalid("the MSCONS must name one issuer and recipient"))?;
    if issuer != super::geschaeftsdatenanfrage::issuing_party(state, &["NB"], None)? {
        return Err(invalid("the profile must be issued by the configured NB"));
    }
    let document = crate::adapters::document_number(&msg)
        .ok_or_else(|| invalid("the profile must name one BGM document"))?;
    let key = mako_mabis::issued_profile_key(issuer, lf, document);
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    if let Some(known) =
        super::correlated_owner(state, &key, Some(PROFIL_WORKFLOW_NAME), None).await?
    {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let fv = latest_format_version();
    let ProfilCommand::ReceiveProfile {
        pid,
        sender,
        receiver,
        valid_from_month,
        version,
        message_ref,
        dokumentennummer,
        ..
    } = crate::adapters::mabis_profil_registry().dispatch(&msg, &fv)?
    else {
        return Err(invalid("expected a profile"));
    };
    let delivery = Box::new(ProfilData {
        pruefidentifikator: pid,
        art,
        sender,
        receiver,
        valid_from_month,
        version,
        message_ref,
        dokumentennummer,
    });
    let cmd = ProfilCommand::IssueProfile {
        delivery,
        wire: body.message,
    };
    let process_id = spawn_process::<MabisProfilWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(PROFIL_WORKFLOW_NAME, fv),
        cmd,
        &[],
        &[&key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

pub(super) fn cmd_mabis_zuordnungsermaechtigung_uebermitteln<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(send_zuordnungsermaechtigung(state, payload))
}

/// The BKV sends its Zuordnungsermächtigung 55071 / 55072 to the NB
/// (BK6-24-174 Anlage 3 (MaBiS) Kap. 10.2 / 10.3): built from the (ZRT, BG,
/// BK, LF) key and the day, checked against its AHB column before anything is
/// written, and finished once queued — no Antwort follows.
async fn send_zuordnungsermaechtigung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_mabis::{
        BilanzierungsgebietId, BilanzkreisId, MabisZpLifecycleWorkflow, ZpLifecycleCommand,
        ZpLifecycleState, ZpVorgang, Zuordnungsermaechtigung, zp_lifecycle::WORKFLOW_NAME,
        zp_lifecycle::ZpRequestReference,
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        /// `aktivierung` (55071) or `deaktivierung` (55072).
        vorgang: ZpVorgang,
        /// MP-ID of the NB.
        nb_mp_id: String,
        /// MP-ID of the Lieferant ermächtigt.
        lf_mp_id: String,
        bilanzkreis: String,
        bilanzierungsgebiet: String,
        zeitreihentyp: String,
        /// The German day the Ermächtigung begins or ends, `YYYY-MM-DD`.
        datum: String,
        /// `BGM` DE 1004; generated when absent.
        #[serde(default)]
        dokumentennummer: Option<String>,
    }
    let body: Request = mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let invalid = |msg: String| DispatchError::InvalidPayload(msg);
    let ermaechtigung = Zuordnungsermaechtigung {
        lf: MarktpartnerCode::new(body.lf_mp_id.trim()),
        bilanzkreis: BilanzkreisId::new(body.bilanzkreis.trim())
            .map_err(|e| invalid(format!("\"bilanzkreis\": {e}")))?,
        bilanzierungsgebiet: BilanzierungsgebietId::new(body.bilanzierungsgebiet.trim())
            .map_err(|e| invalid(format!("\"bilanzierungsgebiet\": {e}")))?,
        zeitreihentyp: body.zeitreihentyp.trim().to_owned(),
        datum: time::Date::parse(
            body.datum.trim(),
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .map_err(|e| invalid(format!("\"datum\" must be YYYY-MM-DD: {e}")))?,
    };
    if ermaechtigung.lf.as_str().is_empty() || body.nb_mp_id.trim().is_empty() {
        return Err(invalid("\"lf_mp_id\" and \"nb_mp_id\" are required".into()));
    }
    let sender = MarktpartnerCode::new(super::geschaeftsdatenanfrage::issuing_party(
        state,
        &["BKV"],
        None,
    )?);
    let dokument = match body.dokumentennummer.as_deref().map(str::trim) {
        Some(n) if n.is_empty() || n.chars().count() > 35 => {
            return Err(invalid(
                "\"dokumentennummer\" must be BGM DE 1004's an..35".into(),
            ));
        }
        Some(n) => n.to_owned(),
        None => format!("ZE{}", uuid::Uuid::new_v4().simple()),
    };
    let message_ref = MessageRef::new(uuid::Uuid::new_v4().simple().to_string());
    // The NB keys its process on the BKV and the `IDE+24` Vorgangsnummer
    // (`zuordnungsermaechtigung::geschaeftsschluessel`); the BKV's own uses
    // the same shape.
    let key = format!(
        "zuordnungsermaechtigung|{}|{}",
        sender.as_str(),
        message_ref.as_str()
    );
    let command = ZpLifecycleCommand::SendZuordnungsermaechtigung {
        vorgang: body.vorgang,
        ermaechtigung,
        sender: sender.clone(),
        empfaenger: MarktpartnerCode::new(body.nb_mp_id.trim()),
        original: ZpRequestReference {
            document: dokument,
            transaction: message_ref.as_str().to_owned(),
            related_point: None,
        },
        heute: mako_fristen::heute(),
        message_ref,
    };
    let fv = latest_format_version();
    let geplant = MabisZpLifecycleWorkflow::handle(&ZpLifecycleState::New, command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &geplant.outbox)?;
    let process_id = spawn_process::<MabisZpLifecycleWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, fv),
        command,
        &[],
        &[key.as_str()],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

#[cfg(test)]
mod summenzeitreihe_reference_tests {
    use std::sync::Arc;

    use mako_engine::ids::TenantId;
    use mako_engine::outbox::OutboxStore as _;

    use super::*;

    const NB_MP_ID: &str = "9900357000004";

    async fn state() -> CommandsApiState {
        let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("open in-memory SlateDB");
        CommandsApiState {
            tenant_id: TenantId::from_tenant(NB_MP_ID),
            tenant: "stadtwerke-test".to_owned(),
            parties: crate::party_registry::MpIdRegistry::single(NB_MP_ID),
            configured_marktrollen: vec!["NB".to_owned()],
            max_body_bytes: 1_048_576,
            snapshot_interval: 100,
            cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
            snapshot_store: store.as_snapshot_store(),
            malo_cache: Arc::new(SlateDbMaloCache::new(
                store.clone(),
                TenantId::from_tenant(NB_MP_ID),
            )),
            maloid_result_cache: MaloIdentResultCache::new(store.clone()),
            store: Arc::new(store),
            marktd_client: None,
        }
    }

    /// The reference the `202` names is the one the MSCONS goes out with.
    ///
    /// `netzbilanzd` records it on the acked series, and the BIKO's answer
    /// names the Summenzeitreihe by it; a `202` naming nothing left the filer
    /// recording a placeholder that matches no answer.
    #[tokio::test]
    async fn the_accepted_reference_is_the_filed_one() {
        let state = state().await;
        let payload = serde_json::json!({
            "mabis_zp_id": "DE0001112223334445556667778889990",
            "bilanzierungsgebiet_id": "11YR00000000000U",
            "balancing_period": "202601",
            "series":"ZA5",
            "version": "20260205120000+00",
            "receiver_mp_id": "9900000000002",
            "obis_code": "1-1:1.29.0",
            "pruefidentifikator": 13003,
            "intervals": [{ "from": "202512312300+00", "to": "202512312315+00", "quantity_kwh": "1.5" }],
        });
        let DispatchOutcome::Spawned { process_id } = super::als(
            mako_engine::envelope::Akteur::System,
            dispatch_mabis_summenzeitreihe_uebermitteln(&state, &payload),
        )
        .await
        .expect("dispatched") else {
            panic!("a Summenzeitreihe spawns its filing");
        };
        let named = filed_message_ref(
            mako_markt::commands::MABIS_SUMMENZEITREIHE_UEBERMITTELN,
            process_id,
        )
        .expect("the 202 names the filed reference");
        let pending = state.store.pending_now(10).await.expect("read outbox");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].payload["message_ref"], named.as_str());
        // …and it is the reference the renderer writes into `UNH` DE 0062.
        assert_eq!(
            crate::orchestrator::edifact_renderer::msg_ref_from_uuid(&named),
            named
        );
        assert!(filed_message_ref("gpke.lieferbeginn.anmelden", process_id).is_none());
    }
}
