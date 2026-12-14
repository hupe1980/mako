//! GaBi Gas command wrappers and dispatchers.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;

/// Settle or dispute a GaBi Gas billing INVOIC — the whole family, PIDs 31007,
/// 31008 and 31010.
///
/// One workflow answers all three, so one command pair does too. `invoicd`
/// dispatches it for 31007/31008 after the plausibility check (including MMM
/// Gas price check 6 against Trading Hub Europe MMMA prices); the
/// Kapazitätsrechnung 31010 has no price basis to check against and is answered
/// by an operator through the same command.
///
/// Business key = `invoice_ref`.
pub(super) async fn dispatch_gabi_gas_invoic(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    settle: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let invoice_ref = extract_invoice_ref(payload)?;
    let reason = payload
        .get("ablehnungsgrund")
        .and_then(|v| v.as_str())
        .unwrap_or("Automatisch ermittelte Abweichung — GaBi Gas Rechnung")
        .to_owned();
    let message_ref = remadv_message_ref(payload);
    let antwort = remadv_antwort(payload);
    let identity = decision_identity(
        state,
        &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
        GABI_GAS_INVOIC_WORKFLOW_NAME,
        payload,
    )
    .await?;
    dispatch_to_identity::<GaBiGasInvoicWorkflow, _>(state, identity, &[], move || {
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

pub(super) fn cmd_gabi_gas_rechnung_annehmen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_gas_invoic(s, p, true))
}

pub(super) fn cmd_gabi_gas_rechnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_gas_invoic(s, p, false))
}

// ── DVGW sending side: nomination, its answer, Mehr-/Mindermengen ────────────

/// One `LIN` position of a nomination, out of the command payload.
///
/// The wire states a **rate** per period (`QTY` in `KW1`, kWh/h), so a
/// position carries its `mengen` with their bounds rather than a single
/// figure — an energy without the period it applies to cannot be nominated.
fn nomination_positions(
    payload: &serde_json::Value,
) -> Result<Vec<mako_gabi_gas::NominationPosition>, DispatchError> {
    let bad = |what: &str| DispatchError::InvalidPayload(what.to_owned());
    let entries = payload
        .get("positionen")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            bad(
                "payload must contain a non-empty \"positionen\" array — a nomination \
                 states at least one point",
            )
        })?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let field = |name: &str| {
            entry
                .get(name)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        };
        let ort = field("ort").ok_or_else(|| bad("every Position needs an \"ort\""))?;
        let mut mengen = Vec::new();
        for m in entry
            .get("mengen")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let instant = |name: &str| -> Result<time::OffsetDateTime, DispatchError> {
                let raw = m
                    .get(name)
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| bad(&format!("every Menge needs \"{name}\" (RFC 3339)")))?;
                time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
                    .map_err(|e| bad(&format!("\"{name}\" {raw:?} is not RFC 3339: {e}")))
            };
            let kwh_pro_h = m
                .get("kwh_pro_h")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    bad(
                        "every Menge needs \"kwh_pro_h\" as a decimal string — a rate in \
                         kWh/h, and a JSON float would carry a binary rounding error into \
                         what is settled",
                    )
                })?
                .parse::<rust_decimal::Decimal>()
                .map_err(|e| bad(&format!("\"kwh_pro_h\" is not a decimal: {e}")))?;
            mengen.push(mako_gabi_gas::NominationMenge {
                von: instant("von")?,
                bis: instant("bis")?,
                kwh_pro_h,
            });
        }
        if mengen.is_empty() {
            return Err(bad("every Position needs a non-empty \"mengen\" array"));
        }
        out.push(mako_gabi_gas::NominationPosition {
            ort_qualifier: field("ort_qualifier").unwrap_or("Z19").to_owned(),
            ort: ort.to_owned(),
            richtung: field("richtung")
                .ok_or_else(|| {
                    bad("every Position needs a \"richtung\" — Z02 Einspeisung or Z03 Ausspeisung")
                })?
                .to_owned(),
            bilanzkreis_intern: field("bilanzkreis_intern")
                .ok_or_else(|| bad("every Position needs a \"bilanzkreis_intern\""))?
                .to_owned(),
            bilanzkreis_extern: field("bilanzkreis_extern").map(str::to_owned),
            mengen,
        });
    }
    Ok(out)
}

fn gas_day_of(payload: &serde_json::Value, field: &str) -> Result<GasDay, DispatchError> {
    let raw = payload.get(field).and_then(|v| v.as_str()).ok_or_else(|| {
        DispatchError::InvalidPayload(format!("payload must contain \"{field}\" (YYYY-MM-DD)"))
    })?;
    GasDay::parse(raw).map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "\"{field}\" {raw:?} is not a gas day (YYYY-MM-DD): {e}"
        ))
    })
}

fn message_ref_of(payload: &serde_json::Value, field: &str) -> mako_engine::types::MessageRef {
    payload
        .get(field)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map_or_else(
            || mako_engine::types::MessageRef::new(uuid::Uuid::new_v4().simple().to_string()),
            mako_engine::types::MessageRef::new,
        )
}

/// Nominate a gas day: the NOMINT a Transportkunde sends its NB or the MGV.
///
/// Business key = the nomination's own Zuordnung (Gastag, Ort, Bilanzkreis
/// intern, Bilanzkreis extern), built through `dvgw-edi` so the NOMRES that
/// answers it — which carries no reference back — resolves to the same
/// process.
pub(super) async fn dispatch_gabi_nominierung_senden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let pruefidentifikator = payload
        .get("pruefidentifikator")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"pruefidentifikator\" — 70030 at a physical point, \
                 70031 at the Virtueller Handelspunkt, 70032 Flexibilitätsübertragung, \
                 70033 gebündelt"
                    .into(),
            )
        })?;
    let gas_day = gas_day_of(payload, "gastag")?;
    let positions = nomination_positions(payload)?;
    let nomination_ref = message_ref_of(payload, "nomination_ref");
    let receiver_eic = payload
        .get("empfaenger")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"empfaenger\" — the NB or MGV the nomination is \
                 addressed to"
                    .into(),
            )
        })?
        .to_owned();
    let sender_eic = state
        .parties
        .mp_id_for_role("TK")
        .ok_or_else(|| {
            DispatchError::InvalidPayload("Gas nomination requires a configured TK party".into())
        })?
        .to_owned();
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let response =
        mako_gabi_gas::nomination::confirmation_pid(pruefidentifikator).ok_or_else(|| {
            invalid("the Transportkunde can issue NOMINT 70030, 70031, 70032 or 70033")
        })?;
    if payload.get("korrigiert").is_some() {
        return Err(invalid(
            "SG1 RFF+AGO is reserved for 70034 forwarding between network operators",
        ));
    }
    let business_key = mako_gabi_gas::nomination::nomination_reply_key(
        mako_gabi_gas::nomination::NominationRichtung::Gesendet,
        &sender_eic,
        &receiver_eic,
        response,
        gas_day,
        &positions,
    );
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&business_key).await;
    if let Some(known) = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &business_key)
        .await?
        .into_iter()
        .find(|id| id.workflow_id.name.as_ref() == GABI_GAS_NOMINATION_WORKFLOW_NAME)
    {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: business_key,
        });
    }
    let deadline = gas_day.nomres_deadline_utc();
    let command = NominationCommand::SendNomination {
        pruefidentifikator,
        sender_eic,
        receiver_eic,
        gas_day,
        nomination_ref,
        positions,
    };
    let process_id = spawn_process::<GaBiGasNominationWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(GABI_GAS_NOMINATION_WORKFLOW_NAME, latest_format_version()),
        command,
        &[(mako_gabi_gas::NOMRES_DEADLINE_LABEL, deadline)],
        &[&business_key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Answer a nomination addressed to this tenant: the NOMRES the NB or MGV owes.
///
/// Business key = the nomination's Zuordnung, so the answer resumes the
/// process the inbound NOMINT opened.
pub(super) async fn dispatch_gabi_nominierung_beantworten(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let pruefidentifikator = payload
        .get("pruefidentifikator")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"pruefidentifikator\" — 70036 Bestätigung, 70038 VHP-Bestätigung or 70039 \
                 Bestätigung Flexibilitätsübertragung"
                    .into(),
            )
        })?;
    let gas_day = gas_day_of(payload, "gastag")?;
    // The answer resumes the process the NOMINT opened, so the key comes from
    // the nomination's own positions.
    let nominated = nomination_positions(payload)?;
    let acceptance = match payload.get("entscheidung").and_then(|v| v.as_str()) {
        Some("bestaetigt") => NomresAcceptance::Accepted,
        Some("teilweise") => NomresAcceptance::PartiallyAccepted,
        Some("abgelehnt") => NomresAcceptance::Rejected,
        other => {
            return Err(DispatchError::InvalidPayload(format!(
                "unknown \"entscheidung\" {other:?}; valid: bestaetigt, teilweise, abgelehnt"
            )));
        }
    };
    // A curtailment states the positions the match produced; a confirmation
    // restates the nomination's own.
    let confirmed = match payload.get("bestaetigte_positionen") {
        Some(_) => Some(nomination_positions_from(
            payload,
            "bestaetigte_positionen",
        )?),
        None => None,
    };
    let nomres_ref = message_ref_of(payload, "nomres_ref");
    let requester = payload
        .get("nomination_sender")
        .and_then(serde_json::Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "the original NOMINT must name its nomination_sender".into(),
            )
        })?;
    let selected = payload
        .get("responder")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| DispatchError::InvalidPayload(format!("responder: {e}")))?;
    let responder = super::geschaeftsdatenanfrage::issuing_party(
        state,
        &["GNB", "NB", "MGV"],
        selected.as_ref(),
    )?;
    let business_key = mako_gabi_gas::nomination::nomination_reply_key(
        mako_gabi_gas::nomination::NominationRichtung::Empfangen,
        requester,
        responder,
        pruefidentifikator,
        gas_day,
        &nominated,
    );
    dispatch_to_process::<GaBiGasNominationWorkflow, _>(
        state,
        &business_key,
        GABI_GAS_NOMINATION_WORKFLOW_NAME,
        move || NominationCommand::SendNomres {
            pruefidentifikator,
            nomres_ref,
            acceptance,
            confirmed,
        },
    )
    .await
}

/// [`nomination_positions`] reading a differently named array.
fn nomination_positions_from(
    payload: &serde_json::Value,
    field: &str,
) -> Result<Vec<mako_gabi_gas::NominationPosition>, DispatchError> {
    let lifted =
        serde_json::json!({ "positionen": payload.get(field).cloned().unwrap_or_default() });
    nomination_positions(&lifted)
}

/// Report a Netzkonto's Mehr-/Mindermenge: the SSQNOT the NB sends the MGV.
///
/// Business key = the published 2-Tupel (Netzkonto, Netzbetreiber) plus the
/// Abrechnungszeitraum, so a later report for the same period resumes the
/// process holding the earlier one.
pub(super) async fn dispatch_gabi_mehrmindermengen_melden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let bad = |what: &str| DispatchError::InvalidPayload(what.to_owned());
    let str_field = |name: &'static str| {
        payload
            .get(name)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| DispatchError::InvalidPayload(format!("payload must contain {name:?}")))
    };
    let date = |name: &'static str| -> Result<time::Date, DispatchError> {
        let raw = str_field(name)?;
        time::Date::parse(&raw, &time::format_description::well_known::Iso8601::DATE)
            .map_err(|e| DispatchError::InvalidPayload(format!("{name:?} is not a date: {e}")))
    };
    let decimal = |name: &'static str| -> Result<rust_decimal::Decimal, DispatchError> {
        let raw = payload.get(name).and_then(|v| v.as_str()).unwrap_or("0");
        raw.parse::<rust_decimal::Decimal>()
            .map_err(|e| DispatchError::InvalidPayload(format!("{name:?} is not a decimal: {e}")))
    };
    let verfahren = match payload.get("verfahren").and_then(|v| v.as_str()) {
        Some("slp") => mako_gabi_gas::MmmVerfahren::Slp,
        Some("rlm") => mako_gabi_gas::MmmVerfahren::Rlm,
        other => {
            return Err(DispatchError::InvalidPayload(format!(
                "unknown \"verfahren\" {other:?}; valid: slp, rlm (rlm only for Zeiträume \
                 before {})",
                dvgw_edi::SSQNOT_RLM_CUTOFF
            )));
        }
    };
    let data = mako_gabi_gas::MehrMindermengenData {
        pruefidentifikator: match verfahren {
            mako_gabi_gas::MmmVerfahren::Slp => 70_095,
            mako_gabi_gas::MmmVerfahren::Rlm => 70_096,
        },
        netzbetreiber: state.own_mp_id(&["GNB"], "")?,
        marktgebietsverantwortlicher: str_field("marktgebietsverantwortlicher")?,
        netzkonto: str_field("netzkonto")?,
        zeitraum_von: date("zeitraum_von")?,
        zeitraum_bis: date("zeitraum_bis")?,
        verfahren,
        mehrmenge_kwh: decimal("mehrmenge_kwh")?,
        mindermenge_kwh: decimal("mindermenge_kwh")?,
        message_ref: message_ref_of(payload, "message_ref"),
    };
    if data.netzkonto.is_empty() {
        return Err(bad("\"netzkonto\" must not be empty"));
    }
    let business_key = format!(
        "{}|{}..{}",
        dvgw_edi::CorrelationKey {
            zuordnung: dvgw_edi::Zuordnung::MehrMindermengen,
            elements: vec![data.netzkonto.clone(), data.netzbetreiber.clone()],
        },
        data.zeitraum_von,
        data.zeitraum_bis
    );
    dispatch_to_process::<GaBiGasMehrMindermengenWorkflow, _>(
        state,
        &business_key,
        mako_gabi_gas::MEHR_MINDERMENGEN_WORKFLOW_NAME,
        move || MehrMindermengenCommand::Melden(data.clone()),
    )
    .await
}

pub(super) fn cmd_gabi_nominierung_senden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_nominierung_senden(s, p))
}

pub(super) fn cmd_gabi_nominierung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_nominierung_beantworten(s, p))
}

pub(super) fn cmd_gabi_mehrmindermengen_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_mehrmindermengen_melden(s, p))
}

// ── MMM Allokationsliste Gas — the GNB's Ablehnung (ORDRSP 19110) ────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GasSubscription {
    nb_mp_id: rubo4e::identifiers::MarktpartnerId,
    document: String,
    month: String,
}

pub(super) fn cmd_gabi_allokationsliste_abonnieren<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        use mako_engine::workflow::Workflow as _;
        use mako_gpke::allokationsliste::{
            AllokationslisteCommand, AllokationslisteState, GpkeAllokationslisteWorkflow,
            WORKFLOW_NAME,
        };
        let body: GasSubscription = serde_json::from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let nb = body.nb_mp_id.as_ref();
        let lf = state.own_mp_id(&["LFG"], "")?;
        let document = body.document.as_str();
        if document.trim().is_empty()
            || document.trim() != document
            || document.chars().count() > 35
        {
            return Err(DispatchError::InvalidPayload(
                "document must identify the ORDERS in BGM DE 1004 (an..35)".into(),
            ));
        }
        let start = time::Date::parse(
            &format!("{}-01", body.month),
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .map_err(|_| DispatchError::InvalidPayload("month must be YYYY-MM".into()))?;
        // ORDERS AHB 1.1b ch. 4.2 p. 23 [514]: the current Liefermonat is the earliest start.
        let now = mako_fristen::berlin_now();
        let gas_day = if now.hour() < 6 {
            now.date().previous_day().expect("current gas day")
        } else {
            now.date()
        };
        if (start.year(), start.month()) < (gas_day.year(), gas_day.month()) {
            return Err(DispatchError::InvalidPayload(
                "month precedes the current Gas delivery month".into(),
            ));
        }
        let key = mako_gabi_gas::mmma::anforderung_key(&lf, nb, document);
        let command = AllokationslisteCommand::SendAnforderung {
            orders_pid: mako_gabi_gas::mmma::ORDERS_ANFRAGE_PID,
            nb_mp_id: MarktpartnerCode::new(nb),
            malo: None,
            message_ref: MessageRef::new(crate::edifact_renderer::msg_ref_from_uuid(
                &uuid::Uuid::new_v4().to_string(),
            )),
            payload: serde_json::json!({"sender": lf, "document_id": document, "abonnement": "Z01", "zeitintervall": body.month.replace('-', "")}),
        };
        let fv = latest_format_version();
        let planned =
            GpkeAllokationslisteWorkflow::handle(&AllokationslisteState::New, command.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &planned.outbox)?;
        let _guard = crate::ingest_dispatcher::business_key_locks()
            .acquire(&key)
            .await;
        use mako_engine::registry::ProcessRegistry as _;
        if let Some(original) = state
            .store
            .as_process_registry()
            .lookup_correlated(state.tenant_id, &key)
            .await
            .map_err(DispatchError::Engine)?
            .into_iter()
            .find(|id| id.workflow_id.name.as_ref() == WORKFLOW_NAME)
        {
            let process_id = original.process_id;
            let issued =
                mako_engine::process::Process::<GpkeAllokationslisteWorkflow, _>::from_identity(
                    state.store.clone(),
                    original,
                );
            let held = match issued.state().await? {
                AllokationslisteState::AnforderungGesendet(original)
                | AllokationslisteState::Abgelehnt {
                    anforderung: original,
                    ..
                }
                | AllokationslisteState::DatenErhalten {
                    anforderung: original,
                    ..
                } => original.subscription,
                AllokationslisteState::New | AllokationslisteState::Einzelmeldung(_) => None,
            };
            if held.is_some_and(|s| s.month == body.month.replace('-', "")) {
                return Ok(DispatchOutcome::Dispatched { process_id });
            }
            return Err(DispatchError::InvalidPayload(format!(
                "ORDERS {document} already identifies a different subscription"
            )));
        }
        let process_id = spawn_process::<GpkeAllokationslisteWorkflow>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(WORKFLOW_NAME, fv),
            command,
            &[],
            &[&key],
        )
        .await?;
        Ok(DispatchOutcome::Spawned { process_id })
    })
}

/// Body of `gabi.allokationsliste.ablehnen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllokationslisteAblehnungBody {
    /// MP-ID of the Lieferant — the 17110's `NAD+MS`.
    lf_mp_id: String,
    /// The 17110's `BGM` DE 1004, echoed in `SG1 RFF+ON`.
    dokumentennummer: String,
    /// The code out of `E_0803` / `G_0001`.
    antwortcode: String,
}

pub(super) fn cmd_gabi_allokationsliste_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gabi_allokationsliste_ablehnung(s, p))
}

/// The GNB refuses a Start Abo of the marktlokationsscharfen Allokationsliste
/// Gas on ORDRSP 19110 (ORDRSP AHB 1.1b Kap. 4.2, S. 15–16). The rendered
/// ORDRSP passes the pre-send gate before anything is written.
async fn dispatch_gabi_allokationsliste_ablehnung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_gabi_gas::{GaBiGasMmmaWorkflow, MMMA_WORKFLOW_NAME, MmmaCommand};
    let body: AllokationslisteAblehnungBody = serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))?;
    let nonempty = |raw: &str, field: &str| -> Result<String, DispatchError> {
        let t = raw.trim();
        if t.is_empty() {
            return Err(DispatchError::InvalidPayload(format!(
                "{field:?} must not be empty"
            )));
        }
        Ok(t.to_owned())
    };
    let key = mako_gabi_gas::mmma::anforderung_key(
        &nonempty(&body.lf_mp_id, "lf_mp_id")?,
        &state.own_mp_id(&["GNB"], "")?,
        &nonempty(&body.dokumentennummer, "dokumentennummer")?,
    );
    let cmd = MmmaCommand::SendAblehnung {
        antwortcode: nonempty(&body.antwortcode, "antwortcode")?,
        message_ref: MessageRef::new(crate::edifact_renderer::msg_ref_from_uuid(
            &uuid::Uuid::new_v4().to_string(),
        )),
    };
    dispatch_to_process_in_version::<GaBiGasMmmaWorkflow, _>(
        state,
        &key,
        MMMA_WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let out = GaBiGasMmmaWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}
