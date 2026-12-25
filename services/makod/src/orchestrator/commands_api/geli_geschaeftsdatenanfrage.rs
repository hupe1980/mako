//! GeLi Gas Geschäftsdatenanfrage (BK7-24-01-009 Anlage Kap. 4.4) — the three
//! outbound legs: ORDERS 17101 / 17126, UTILMD 44035 / 44060, ORDRSP 19101.
//!
//! Requests and replies name the same original document, requester and NB.

use mako_geli_gas::geschaeftsdatenanfrage::{
    Anfragender, GdaGasAnfrage, GdaGasCommand, GdaGasState, GeliGasGeschaeftsdatenanfrageWorkflow,
    WORKFLOW_NAME, anfragender_key, netzbetreiber_key,
};

use rubo4e::identifiers::MarktpartnerId;

use super::*;

/// Body of `geli.geschaeftsdatenanfrage.anfragen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnfrageBody {
    /// The Markt- or Messlokation asked about — `SG2 LOC+172`.
    lokation_id: String,
    /// MP-ID of the Gasnetzbetreiber asked.
    nb_mp_id: MarktpartnerId,
    /// The issuing MP-ID when the deployment represents both a Strom and a Gas MSB.
    #[serde(default, deserialize_with = "super::present_selector")]
    sender_mp_id: Option<MarktpartnerId>,
    /// The Anfrage-Nummer (`BGM` DE 1004, `an..35`); generated when absent.
    #[serde(default)]
    anfrage_nummer: Option<String>,
}

/// Body of `geli.geschaeftsdatenanfrage.beantworten`. The answer to a
/// Lieferant (44035) is the Marktlokation's record marktd holds on the
/// Stichtag; `stammdaten` carries the answer to a Messstellenbetreiber
/// (44060) whole, and replaces marktd's record where it is given.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AntwortBody {
    /// MP-ID of the Anfragender — the ORDERS' `NAD+MS`.
    anfragender_mp_id: MarktpartnerId,
    /// The ORDERS' `BGM` DE 1004.
    anfrage_nummer: String,
    /// The day whose record the answer states, `YYYY-MM-DD`; today when absent.
    #[serde(default)]
    stichtag: Option<String>,
    /// The Stammdaten the UTILMD transmits, segment by segment.
    #[serde(default)]
    stammdaten: Option<mako_engine::payload::Stammdaten>,
}

/// Body of `geli.geschaeftsdatenanfrage.ablehnen`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AblehnungBody {
    /// MP-ID of the Anfragender — the ORDERS' `NAD+MS`.
    anfragender_mp_id: MarktpartnerId,
    /// The ORDERS' `BGM` DE 1004.
    anfrage_nummer: String,
    /// The Ablehnungscode — `G_0049` to a LF, `E_3004` to a MSB.
    antwortcode: String,
}

fn parse_body<T: serde::de::DeserializeOwned>(
    payload: &serde_json::Value,
) -> Result<T, DispatchError> {
    serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))
}

fn required<'a>(raw: &'a str, field: &str) -> Result<&'a str, DispatchError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DispatchError::InvalidPayload(format!(
            "{field:?} must not be empty"
        )));
    }
    Ok(trimmed)
}

/// The Anfrage-Nummer rides `BGM` DE 1004, `an..35` (ORDERS MIG 1.4c).
fn anfrage_nummer(raw: &str) -> Result<&str, DispatchError> {
    let nummer = required(raw, "anfrage_nummer")?;
    if nummer.chars().count() > 35 {
        return Err(DispatchError::InvalidPayload(format!(
            "\"anfrage_nummer\" {nummer:?} exceeds BGM DE 1004's an..35"
        )));
    }
    Ok(nummer)
}

pub(super) fn cmd_geli_geschaeftsdatenanfrage_anfragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_anfrage(s, p))
}

pub(super) fn cmd_geli_geschaeftsdatenanfrage_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_antwort(s, p))
}

pub(super) fn cmd_geli_geschaeftsdatenanfrage_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_ablehnung(s, p))
}

/// The LF or MSB sends ORDERS 17101 / 17126 to the Gasnetzbetreiber and opens
/// the process the UTILMD 44035 / 44060 or the ORDRSP 19101 resumes. The
/// Anfragender holds no Frist of its own: Kap. 4.4 binds the NB's answer.
async fn dispatch_anfrage(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: AnfrageBody = parse_body(payload)?;
    let nb = body.nb_mp_id.as_ref();
    let rolle = if super::geschaeftsdatenanfrage::requester_role(state)? == "LF" {
        Anfragender::Lf
    } else {
        Anfragender::Msb
    };
    // ORDERS AHB 1.1b, ch. 4.1.1.2, p. 11: 17101 names a MaLo, 17126 a MeLo.
    let id = body.lokation_id.trim();
    let lokation_id = match rolle {
        Anfragender::Lf => MaloId::new(id).map(String::from),
        Anfragender::Msb => MeloId::new(id).map(String::from),
    }
    .map_err(|error| {
        DispatchError::InvalidPayload(format!(
            "invalid lokation_id for {}: {error}",
            rolle.anfrage_pid()
        ))
    })?;
    let nummer = match body.anfrage_nummer.as_deref() {
        Some(raw) => anfrage_nummer(raw)?.to_owned(),
        None => format!("GDA{}", uuid::Uuid::new_v4().simple()),
    };
    let roles: &[&str] = match rolle {
        Anfragender::Lf => &["LFG"],
        Anfragender::Msb => &["MSB", "GMSB"],
    };
    let sender =
        super::geschaeftsdatenanfrage::issuing_party(state, roles, body.sender_mp_id.as_ref())?;
    let key = anfragender_key(sender, nb, &nummer);

    let occupancy =
        find_occupying_process::<GeliGasGeschaeftsdatenanfrageWorkflow>(state, &key, WORKFLOW_NAME)
            .await?;
    if let Some(process_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id,
            malo_id: nummer,
        });
    }

    let command = GdaGasCommand::SendAnfrage {
        anfrage: GdaGasAnfrage {
            anfragender_rolle: rolle,
            anfragender: MarktpartnerCode::new(sender),
            netzbetreiber: MarktpartnerCode::new(nb),
            lokation_id,
            anfrage_nummer: MessageRef::new(nummer),
            received_order_digest: None,
        },
    };
    let process_id = spawn_process::<GeliGasGeschaeftsdatenanfrageWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, latest_format_version()),
        command,
        &[],
        &[key.as_str()],
    )
    .await?;
    drop(occupancy);
    Ok(DispatchOutcome::Spawned { process_id })
}

/// The Gasnetzbetreiber answers an inbound 17101 / 17126 with the Stammdaten
/// it holds. The answer is checked against its AHB profile before anything is
/// written — the check the pre-send gate runs.
async fn dispatch_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: AntwortBody = parse_body(payload)?;
    let key = netzbetreiber_key(
        body.anfragender_mp_id.as_ref(),
        &state.own_mp_id(&["GNB"], "")?,
        anfrage_nummer(&body.anfrage_nummer)?,
    );
    let current =
        super::current_state::<GeliGasGeschaeftsdatenanfrageWorkflow>(state, &key, WORKFLOW_NAME)
            .await?;
    let GdaGasState::Offen(anfrage) = current.offen() else {
        return Err(DispatchError::InvalidPayload(format!(
            "the Geschäftsdatenanfrage {} of {} is not open for an answer (state {})",
            body.anfrage_nummer,
            body.anfragender_mp_id,
            current.status_str()
        )));
    };
    let stammdaten = match body.stammdaten {
        Some(stammdaten) => stammdaten,
        None if anfrage.anfragender_rolle == Anfragender::Lf => {
            let stichtag = match body.stichtag.as_deref() {
                Some(raw) => super::eog_stammdaten::stichtag(raw)?,
                None => mako_fristen::heute(),
            };
            let sd = super::eog_stammdaten::lesen(state, &anfrage.lokation_id, stichtag).await?;
            super::eog_stammdaten::gas_44035(&sd)?
        }
        // The 44060 is the Messlokation's record — Turnusablesung, Zählertyp
        // and -größe, Befestigungsart, Messwerterfassung (UTILMD AHB Gas 1.2
        // Kap. 5.14) — which marktd does not hold.
        None => {
            return Err(DispatchError::NotImplemented(
                "the answer 44060 to a Messstellenbetreiber is not assembled from marktd: \
                 pass \"stammdaten\""
                    .to_owned(),
            ));
        }
    };
    let cmd = GdaGasCommand::SendAntwort {
        message_ref: MessageRef::new(uuid::Uuid::new_v4().simple().to_string()),
        stammdaten,
    };
    dispatch_to_process_in_version::<GeliGasGeschaeftsdatenanfrageWorkflow, _>(
        state,
        &key,
        WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let out = GeliGasGeschaeftsdatenanfrageWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// The Gasnetzbetreiber refuses an inbound 17101 / 17126 with ORDRSP 19101;
/// the Codeliste follows from the Anfrage (`G_0049` / `E_3004`).
async fn dispatch_ablehnung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: AblehnungBody = parse_body(payload)?;
    let key = netzbetreiber_key(
        body.anfragender_mp_id.as_ref(),
        &state.own_mp_id(&["GNB"], "")?,
        anfrage_nummer(&body.anfrage_nummer)?,
    );
    let antwortcode = required(&body.antwortcode, "antwortcode")?.to_owned();
    dispatch_to_process::<GeliGasGeschaeftsdatenanfrageWorkflow, _>(
        state,
        &key,
        WORKFLOW_NAME,
        move || GdaGasCommand::SendAblehnung {
            antwortcode,
            message_ref: MessageRef::new(uuid::Uuid::new_v4().simple().to_string()),
        },
    )
    .await
}
