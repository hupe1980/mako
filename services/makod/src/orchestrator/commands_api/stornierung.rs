//! The NB's answer to an inbound Anfrage nach Stornierung — UTILMD Strom
//! 55023/55024 on a 55022, UTILMD Gas 44023/44024 on a 44022.
//!
//! The answer is a UTILMD of its own, „zurück an den Absender" (UTILMD AHB
//! Strom 2.2 Kap. 9.6; UTILMD AHB Gas 1.2 Kap. 5.2). The Bestätigung carries
//! `E15`, the only code of `S_0086` / `G_0004`; the Ablehnung one of the three
//! codes of `S_0087` / `G_0003` — `E14` „Ablehnung Sonstiges" with its `FTX+ACB`
//! Erläuterung, `Z14` „Ablehnung (Doppelmeldung)", `ZE1` „zu stornierender
//! Vorgang wurde schon beantwortet".
//!
//! Both parties scope the IDE transaction. Strom also requires the BGM document.

use super::*;

/// Body of `gpke.stornierung.bestaetigen` / `geli.stornierung.bestaetigen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BestaetigungBody {
    /// The 55022's / 44022's `SG4 IDE+24` Vorgangsnummer.
    vorgang_id: String,
}

/// Body of `gpke.stornierung.ablehnen` / `geli.stornierung.ablehnen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AblehnungBody {
    /// The 55022's / 44022's `SG4 IDE+24` Vorgangsnummer.
    vorgang_id: String,
    /// `E14`, `Z14` or `ZE1`.
    antwortcode: String,
    /// The `FTX+ACB` Erläuterung — required with `E14`, refused otherwise.
    #[serde(default)]
    bemerkung: Option<String>,
}

/// One of the three Ablehnungsgründe both Codelisten publish, read Sparte-free.
enum Grund {
    Sonstiges(String),
    Doppelmeldung,
    SchonBeantwortet,
}

fn parse_body<T: serde::de::DeserializeOwned>(
    payload: &serde_json::Value,
) -> Result<T, DispatchError> {
    serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))
}

fn vorgang_id(raw: &str) -> Result<&str, DispatchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DispatchError::InvalidPayload(
            "\"vorgang_id\" must name the Anfrage's SG4 IDE+24 Vorgangsnummer".to_owned(),
        ));
    }
    Ok(trimmed)
}

/// Resolve the Ablehnungsgrund.
///
/// A code outside the Codeliste is refused, and so is a `bemerkung` beside a
/// code that carries no `FTX`: it would be dropped on the wire while the caller
/// believes it was sent.
fn grund(body: &AblehnungBody, codeliste: &str) -> Result<Grund, DispatchError> {
    let bemerkung = body
        .bemerkung
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    match (body.antwortcode.trim(), bemerkung) {
        ("E14", Some(b)) => Ok(Grund::Sonstiges(b.to_owned())),
        ("E14", None) => Err(DispatchError::InvalidPayload(format!(
            "E14 „Ablehnung Sonstiges\" needs its FTX+ACB Erläuterung in \"bemerkung\" \
             ({codeliste})"
        ))),
        ("Z14" | "ZE1", Some(_)) => Err(DispatchError::InvalidPayload(format!(
            "\"bemerkung\" rides only E14 — {} carries no FTX+ACB ({codeliste})",
            body.antwortcode.trim()
        ))),
        ("Z14", None) => Ok(Grund::Doppelmeldung),
        ("ZE1", None) => Ok(Grund::SchonBeantwortet),
        (other, _) => Err(DispatchError::InvalidPayload(format!(
            "\"antwortcode\" must be E14, Z14 or ZE1 ({codeliste}); got {other:?}"
        ))),
    }
}

pub(super) fn cmd_gpke_stornierung_initiieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_stornierung_initiieren(s, p))
}

/// The Lieferant withdraws its own unanswered Anfrage with UTILMD 55022
/// (GPKE Teil 4 Kap. 5; UTILMD AHB Strom 2.2 Kap. 9.6).
///
/// The Anfrage is the one of the Marktlokation still waiting for its answer;
/// where an Anmeldung and a Kündigung both wait, `pid` names which. The 55022
/// is rendered and held against its profile before anything is written, and
/// the Anfrage's process is indexed under the 55022's `IDE+24` so the 55023 /
/// 55024 finds it.
async fn dispatch_gpke_stornierung_initiieren(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::lf_anmeldung::{
        GpkeLfAnmeldungWorkflow, LfAnmeldungCommand, LfAnmeldungState, WORKFLOW_NAME,
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        malo_id: String,
        #[serde(default, deserialize_with = "super::present_selector")]
        pid: Option<u32>,
    }
    let body: Body = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let malo = extract_malo_id(&serde_json::json!({"malo_id": body.malo_id}))?;
    let mut offen = Vec::new();
    for identity in state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, malo.as_str())
        .await
        .map_err(DispatchError::Engine)?
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == WORKFLOW_NAME)
    {
        let current = mako_engine::process::Process::<GpkeLfAnmeldungWorkflow, _>::from_identity(
            state.store.clone(),
            identity.clone(),
        )
        .state()
        .await?;
        if let LfAnmeldungState::Pending(data) = current.offen()
            && body
                .pid
                .is_none_or(|pid| pid == data.pruefidentifikator.as_u32())
        {
            offen.push((identity, current));
        }
    }
    let (parent, current) = match offen.len() {
        1 => offen.remove(0),
        0 => {
            return Err(DispatchError::InvalidPayload(format!(
                "no unanswered Anfrage for {malo} (GPKE Teil 4 Kap. 5)"
            )));
        }
        _ => {
            return Err(DispatchError::InvalidPayload(format!(
                "more than one unanswered Anfrage for {malo}: name \"pid\""
            )));
        }
    };
    let LfAnmeldungState::Pending(data) = current.offen() else {
        unreachable!("only a pending Anfrage is collected")
    };
    let vorgangsnummer = super::vorgangsnummer::neu("T");
    let key = mako_gpke::lf_stornierung::antwort_key(
        data.sender.as_str(),
        data.receiver.as_str(),
        mako_gpke::lf_stornierung::kategorie(data.pruefidentifikator.as_u32()),
        &vorgangsnummer,
    );
    let command = LfAnmeldungCommand::Stornieren {
        dokument: super::vorgangsnummer::neu("D"),
        vorgangsnummer,
    };
    let out = GpkeLfAnmeldungWorkflow::handle(&current, command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &parent.workflow_id.format_version,
        &out.outbox,
    )?;
    dispatch_to_identity::<GpkeLfAnmeldungWorkflow, _>(state, parent, &[&key], || command).await
}

pub(super) fn cmd_gpke_stornierung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_stornierung_antwort(s, p, false))
}

pub(super) fn cmd_gpke_stornierung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_stornierung_antwort(s, p, true))
}

pub(super) fn cmd_geli_stornierung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_stornierung_antwort(s, p, false))
}

pub(super) fn cmd_geli_stornierung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_geli_stornierung_antwort(s, p, true))
}

fn requester(payload: &mut serde_json::Value) -> Result<String, DispatchError> {
    payload
        .as_object_mut()
        .and_then(|b| b.remove("requester_mp_id"))
        .and_then(|id| id.as_str().map(str::to_owned))
        .filter(|id| edi_energy::AgencyCode::for_mp_id(id).is_some())
        .ok_or_else(|| DispatchError::InvalidPayload("requester_mp_id must name the sender".into()))
}

/// Answer an inbound 55022 with UTILMD 55023 (Bestätigung) or 55024
/// (Ablehnung, Codeliste `S_0087`).
async fn dispatch_gpke_stornierung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    ablehnen: bool,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_gpke::{GpkeStornierungCommand, GpkeStornierungWorkflow, StornoAblehnung};
    let mut payload = payload.clone();
    let sender = requester(&mut payload)?;
    let document = payload
        .as_object_mut()
        .and_then(|b| b.remove("document"))
        .and_then(|d| d.as_str().map(str::to_owned))
        .filter(|d| !d.is_empty() && d.trim() == d)
        .ok_or_else(|| {
            DispatchError::InvalidPayload("document must name the 55022 BGM number".into())
        })?;
    // Whoever received the 55022 answers it — the NB, or the Altlieferant on
    // a Kündigung („zurück an den Absender", UTILMD AHB Strom 2.2 Kap. 9.6).
    let receiver = super::ROLLE
        .try_with(|role| {
            state
                .parties
                .mp_id_for_role(role)
                .map(str::to_owned)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "configure an MP-ID for the receiving Strom role".into(),
                    )
                })
        })
        .unwrap_or_else(|_| state.own_mp_id(&["NB", "LF"], "marktrolle"))?;
    let payload = &payload;
    let (transaction, ablehnung) = if ablehnen {
        let body: AblehnungBody = parse_body(payload)?;
        let ablehnung = match grund(&body, mako_gpke::stornierung::ABLEHNUNG_CODELISTE)? {
            Grund::Sonstiges(bemerkung) => StornoAblehnung::Sonstiges { bemerkung },
            Grund::Doppelmeldung => StornoAblehnung::Doppelmeldung,
            Grund::SchonBeantwortet => StornoAblehnung::SchonBeantwortet,
        };
        (vorgang_id(&body.vorgang_id)?.to_owned(), Some(ablehnung))
    } else {
        let body: BestaetigungBody = parse_body(payload)?;
        (vorgang_id(&body.vorgang_id)?.to_owned(), None)
    };
    let key = crate::orchestrator::market_reference::strom_withdrawal_key(
        55022,
        &sender,
        &receiver,
        &document,
        &transaction,
    );
    dispatch_to_process::<GpkeStornierungWorkflow, _>(
        state,
        &key,
        mako_gpke::STORNIERUNG_GPKE_WORKFLOW_NAME,
        move || GpkeStornierungCommand::SendAntwort { ablehnung },
    )
    .await
}

/// Answer an inbound 44022 with UTILMD 44023 (Bestätigung) or 44024
/// (Ablehnung, Codeliste `G_0003`).
async fn dispatch_geli_stornierung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    ablehnen: bool,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_geli_gas::{GeliGasStornierungCommand, GeliGasStornierungWorkflow, StornoAblehnung};
    let mut payload = payload.clone();
    let requester = requester(&mut payload)?;
    let own = super::ROLLE
        .try_with(|role| {
            state
                .parties
                .mp_id_for_role(role)
                .map(str::to_owned)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "configure an MP-ID for the receiving Gas role".into(),
                    )
                })
        })
        .unwrap_or_else(|_| state.own_mp_id(&["GNB", "LFG"], "marktrolle"))?;
    let payload = &payload;
    let (key, ablehnung) = if ablehnen {
        let body: AblehnungBody = parse_body(payload)?;
        let ablehnung = match grund(&body, mako_geli_gas::stornierung::ABLEHNUNG_CODELISTE)? {
            Grund::Sonstiges(bemerkung) => StornoAblehnung::Sonstiges { bemerkung },
            Grund::Doppelmeldung => StornoAblehnung::Doppelmeldung,
            Grund::SchonBeantwortet => StornoAblehnung::SchonBeantwortet,
        };
        (vorgang_id(&body.vorgang_id)?.to_owned(), Some(ablehnung))
    } else {
        let body: BestaetigungBody = parse_body(payload)?;
        (vorgang_id(&body.vorgang_id)?.to_owned(), None)
    };
    let case_key =
        crate::orchestrator::market_reference::incoming_gas_withdrawal(&requester, &own, &key);
    match super::find_identity(state, &case_key, mako_geli_gas::lieferbeginn::WORKFLOW_NAME).await {
        Ok(identity) => {
            let decision = ablehnung.map_or(
                mako_geli_gas::withdrawal::Decision::Confirm,
                mako_geli_gas::withdrawal::Decision::Refuse,
            );
            return super::dispatch_to_identity::<mako_geli_gas::GeliGasSupplierChangeWorkflow, _>(
                state,
                identity,
                &[],
                move || mako_geli_gas::GasSupplierChangeCommand::DecideWithdrawal {
                    transaction: key,
                    decision,
                },
            )
            .await;
        }
        Err(DispatchError::ProcessNotFound { .. }) if ablehnen => {}
        Err(e) => return Err(e),
    }
    dispatch_to_process::<GeliGasStornierungWorkflow, _>(
        state,
        &case_key,
        mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
        move || GeliGasStornierungCommand::SendAntwort { ablehnung },
    )
    .await
}
