//! Modell-2 commands for the LPB, VNB and LF (UTILMD AHB Strom 2.2, ch. 11, pp. 804–816).

use super::*;
use crate::orchestrator::market_reference::{modell_2, modell_2_reply_key};
use mako_emob::modellwechsel::{
    LegWire, ModellwechselCommand, ModellwechselState, Modellwechseldaten,
};
use mako_engine::workflow::Workflow;
use mako_service::market_reference::{Direction, MarketReference};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    malo_id: MaloId,
    recipient_mp_id: rubo4e::identifiers::MarktpartnerId,
    effective_date: String,
    balancing_area: Option<mako_mabis::BilanzierungsgebietId>,
    ngz: Option<mako_mabis::MabisZaehlpunktId>,
    #[serde(default, deserialize_with = "super::present_selector")]
    registration: Option<MarketReference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    malo_id: MaloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    market_reference: Option<MarketReference>,
    codelist: String,
    code: String,
    explanation: Option<String>,
    ngz: Option<mako_mabis::MabisZaehlpunktId>,
    metering: Option<RegistrationMetering>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationMetering {
    msb_mp_id: rubo4e::identifiers::MarktpartnerId,
    msb_role: String,
    obis: rubo4e::identifiers::ObisCode,
    nb_purpose: String,
    lf_purpose: String,
    tso_purpose: String,
}

impl RegistrationMetering {
    fn blocks(
        self,
        malo: &str,
    ) -> Result<Vec<mako_engine::payload::StammdatenBlock>, DispatchError> {
        use mako_engine::payload::{StammdatenBlock, StammdatenSegment};
        if !matches!(self.msb_role.as_str(), "Z39" | "Z40" | "Z41") {
            return Err(DispatchError::InvalidPayload(
                "msb_role must be Z39, Z40 or Z41".into(),
            ));
        }
        let reference = StammdatenSegment {
            tag: "RFF".into(),
            elemente: vec![vec!["Z18".into(), malo.into()]],
        };
        let mut pia = vec![
            vec!["5".into()],
            vec![self.obis.to_pia_string(), "SRW".into()],
        ];
        let obis = self.obis.components();
        if obis.a != Some(1) {
            return Err(DispatchError::InvalidPayload(
                "metering.obis must identify electricity".into(),
            ));
        }
        for (role, purpose) in [
            ("NB", self.nb_purpose),
            ("LF", self.lf_purpose),
            ("ÜNB", self.tso_purpose),
        ] {
            if !mako_markt::lokationsbuendel::verwendungszweck(&purpose).is_some_and(|entry| {
                let allowed = match role {
                    "NB" => entry.nb,
                    "LF" => entry.lf,
                    _ => entry.uenb,
                };
                allowed
                    && entry.nur_verbrauch.is_none_or(|consumption| {
                        matches!((consumption, obis.c), (true, 1) | (false, 2))
                    })
            }) {
                return Err(DispatchError::InvalidPayload(format!(
                    "{purpose:?} is not admitted for {role} and {}",
                    self.obis
                )));
            }
            pia.push(vec![String::new(), purpose, "Z16".into()]);
        }
        Ok(vec![
            StammdatenBlock {
                seq: "Z01".into(),
                zeitraum_id: None,
                segmente: vec![
                    reference.clone(),
                    StammdatenSegment {
                        tag: "CCI".into(),
                        elemente: vec![vec![], vec![], vec!["ZB3".into()]],
                    },
                    StammdatenSegment {
                        tag: "CAV".into(),
                        elemente: vec![vec![
                            "Z91".into(),
                            self.msb_mp_id.to_string(),
                            String::new(),
                            self.msb_role,
                        ]],
                    },
                ],
            },
            StammdatenBlock {
                seq: "Z02".into(),
                zeitraum_id: None,
                segmente: vec![
                    reference,
                    StammdatenSegment {
                        tag: "PIA".into(),
                        elemente: pia,
                    },
                ],
            },
        ])
    }
}

fn own_party<'a>(state: &'a CommandsApiState, expected: &str) -> Result<&'a str, DispatchError> {
    ROLLE
        .try_with(|role| state.parties.mp_id_for_role(role))
        .unwrap_or_else(|_| state.parties.mp_id_for_role(expected))
        .filter(|id| {
            state.parties.ahb_rolle(id) == Some(expected)
                && state.parties.sparte_of(id) == Some(crate::party_registry::RoleSparte::Strom)
        })
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "Modell 2 requires an addressed Strom {expected}"
            ))
        })
}

fn open_request(current: &ModellwechselState, malo: &str) -> Option<MarketReference> {
    let ModellwechselState::Erhalten(data) = current.offen() else {
        return None;
    };
    (data.malo.as_str() == malo).then(|| modell_2(Direction::Inbound, data))
}

/// AWH Modell 2 v1.3, ch. 2.1.2 step 2, p. 19. A supplier paying network use keeps its assignment.
async fn network_use(
    state: &CommandsApiState,
    malo: &str,
    nb: &str,
) -> Result<
    (
        mako_markt::repository::NbContractView,
        mako_markt::repository::VersorgungsStatusRecord,
    ),
    DispatchError,
> {
    let client = state.marktd_client.as_ref().ok_or_else(|| {
        DispatchError::InvalidPayload(
            "the supplier assignment and network-use contract require marktd".into(),
        )
    })?;
    let (contract, supply) = tokio::try_join!(
        client.get_nb_contract_for_malo(malo, mako_fristen::heute()),
        client.get_versorgung(malo)
    )
    .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?;
    let contract = contract
        .filter(|c| c.malo_id == malo && c.nb_mp_id == nb)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "missing network-use contract for this MaLo and VNB".into(),
            )
        })?;
    let supply = supply
        .filter(|s| s.malo_id.as_ref() == malo && s.nb_mp_id == nb)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "missing supplier assignments for this MaLo and VNB".into(),
            )
        })?;
    Ok((contract, supply))
}

pub(super) async fn request<W>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    leg: LegWire,
    workflow: &'static str,
) -> Result<DispatchOutcome, DispatchError>
where
    W: Workflow<State = ModellwechselState, Command = ModellwechselCommand>,
{
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let own = own_party(state, "NB")?;
    let date = super::eog_stammdaten::stichtag(&body.effective_date)?;
    mako_emob::uebergabestelle::Modellwechsel::neu(date)
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let process_date = date
        .format(time::macros::format_description!("[year][month][day]"))
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let malo = body.malo_id.as_ref();
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(malo)
        .await;
    if (leg.anfrage_pid == 55238) != body.balancing_area.is_some()
        || (leg.anfrage_pid == 55242) != body.ngz.is_some()
        || (leg.anfrage_pid == 55240) != body.registration.is_some()
    {
        return Err(DispatchError::InvalidPayload("registration requires balancing_area, assignment end requires registration, and deregistration requires ngz".into()));
    }
    let mut keys = vec![malo.to_owned()];
    if let Some(reference) = body.registration.as_ref() {
        use mako_emob::EmobAnmeldungWorkflow;
        let identity = super::msb_antworten::select_addressed_order::<EmobAnmeldungWorkflow>(
            state,
            malo,
            EmobAnmeldungWorkflow::WORKFLOW_NAME,
            own,
            Some(reference),
            |current| open_request(current, malo),
        )
        .await?;
        let process = mako_engine::process::Process::<EmobAnmeldungWorkflow, _>::from_identity(
            Arc::clone(&state.store),
            identity,
        );
        if process
            .state()
            .await?
            .daten()
            .is_none_or(|data| data.process_date != process_date)
        {
            return Err(DispatchError::InvalidPayload(
                "effective_date must match the registration".into(),
            ));
        }
        let key = format!("emob-assignment-end:{}", reference.key(malo));
        if let Some(existing) = super::correlated_owner(state, &key, None, None).await? {
            return Err(DispatchError::DuplicateProcess {
                process_id: existing.process_id,
                malo_id: malo.into(),
            });
        }
        let (contract, supply) = network_use(state, malo, own).await?;
        if !contract.is_selbstzahler()
            || !supply
                .single_assignment_on(mako_fristen::heute())
                .is_some_and(|assignment| {
                    assignment.zuordnungsbeginn.is_some()
                        && assignment.lf_mp_id == body.recipient_mp_id.as_ref()
                })
        {
            return Err(DispatchError::InvalidPayload("55240 requires a customer-held network-use contract and the sole confirmed LF as recipient".into()));
        }
        keys.push(key);
    } else if date < mako_emob::fristen::fruehester_modellwechsel(mako_fristen::heute()) {
        return Err(DispatchError::InvalidPayload(
            "effective_date is before the earliest Modellwechsel".into(),
        ));
    }
    let data = Modellwechseldaten {
        malo: MaLo::new(malo),
        sender: MarktpartnerCode::new(own),
        receiver: MarktpartnerCode::new(body.recipient_mp_id.to_string()),
        document_number: super::vorgangsnummer::neu(""),
        vorgangsnummer: super::vorgangsnummer::neu(""),
        received_digest: None,
        pruefidentifikator: Pruefidentifikator::const_new(leg.anfrage_pid),
        process_date,
        balancing_area: body.balancing_area,
        ngz: body.ngz,
    };
    let reference = modell_2(Direction::Outbound, &data);
    if !reference.is_valid()
        || own == reference.receiver.id
        || reference.receiver.id.starts_with("98")
    {
        return Err(DispatchError::InvalidPayload(
            "recipient_mp_id must identify a Strom counterparty".into(),
        ));
    }
    keys.push(reference.key(malo));
    // A refusal may omit LOC+Z16. A supplied location must still agree with the original.
    for location in [malo, ""] {
        keys.push(modell_2_reply_key(
            leg.anfrage_pid,
            own,
            &reference.receiver.id,
            location,
            &data.vorgangsnummer,
        ));
    }
    let cmd = ModellwechselCommand::Senden {
        data: Box::new(data),
    };
    let fv = latest_format_version();
    let out = W::handle(&Default::default(), cmd.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &out.outbox)?;
    let keys: Vec<_> = keys.iter().map(String::as_str).collect();
    let process_id = spawn_process::<W>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(workflow, fv),
        cmd,
        &[],
        &keys,
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// E_0510 step 1 depends on the LF's actual 55241 and the delivery of the linked 55240.
async fn check_registration_decision(
    state: &CommandsApiState,
    registration: &MarketReference,
    malo: &str,
    answer: &mako_emob::modellwechsel::EmobAntwort,
) -> Result<(), DispatchError> {
    let key = format!("emob-assignment-end:{}", registration.key(malo));
    let matches = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &key)
        .await?;
    if answer.codeliste == mako_pruefung::emob::EBD_DIREKT_ABLEHNBAR {
        return if matches.is_empty() {
            Ok(())
        } else {
            Err(DispatchError::InvalidPayload(
                "the LF assignment end already started; use E_0510".into(),
            ))
        };
    }
    let timely_refusal = match matches.as_slice() {
        [identity] => assignment_end_refusal(state, identity).await?,
        [] => {
            let (contract, supply) = network_use(state, malo, &registration.receiver.id).await?;
            if contract.is_selbstzahler()
                || !supply
                    .single_assignment_on(mako_fristen::heute())
                    .is_some_and(|lf| {
                        lf.zuordnungsbeginn.is_some() && lf.lf_mp_id == contract.netznutzer_mp_id
                    })
            {
                return Err(DispatchError::InvalidPayload("E_0510 requires the linked assignment end or evidence that the supplier holds network use".into()));
            }
            Some(false)
        }
        _ => {
            return Err(DispatchError::InvalidPayload(
                "multiple assignment ends refer to this registration".into(),
            ));
        }
    };
    let facts = mako_pruefung::emob::Anmeldung {
        lf_ablehnung_fristgerecht: timely_refusal,
        fehler: if answer.antwort_code == "A99" {
            mako_pruefung::emob::Fehler::mit(answer.bemerkung.clone().unwrap_or_default())
        } else {
            mako_pruefung::emob::Fehler::keiner()
        },
    };
    match mako_pruefung::emob::pruefe_anmeldung(&facts) {
        mako_pruefung::emob::EmobEntscheidung::Antwort(expected)
            if expected.code == answer.antwort_code =>
        {
            Ok(())
        }
        _ => Err(DispatchError::InvalidPayload(
            "the requested E_0510 code does not follow from the LF's evidenced answer window"
                .into(),
        )),
    }
}

async fn assignment_end_refusal(
    state: &CommandsApiState,
    identity: &mako_engine::ids::ProcessIdentity,
) -> Result<Option<bool>, DispatchError> {
    use mako_emob::modellwechsel::ModellwechselEvent;
    use mako_engine::event_store::EventStore as _;
    let history = state.store.load(identity.stream_id()).await?;
    let lf_answer = history
        .iter()
        .find(|event| event.event_type.as_ref() == "EmobAntwortErhalten")
        .map(|event| event.decode::<ModellwechselEvent>())
        .transpose()
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let timely = if matches!(&lf_answer,Some(ModellwechselEvent::AntwortErhalten{antwort, ..}) if antwort.zustimmung)
    {
        Some(false)
    } else {
        let delivery =
            crate::as4_evidence::As4Evidence::new((*state.store).clone(), state.tenant_id)
                .delivery_leg(identity.process_id, 55240)
                .await?
                .filter(|leg| {
                    history
                        .first()
                        .is_some_and(|event| event.event_id == leg.cause_event_id)
                })
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "the LF's answer window requires evidence of 55240 delivery".into(),
                    )
                })?;
        let due = mako_fristen::antwort::antwort_deadline(55240, delivery.received_at)
            .expect("55240 has a published answer window");
        match lf_answer {
            Some(ModellwechselEvent::AntwortErhalten { antwort, .. }) => {
                antwort.received_at.map(|received| received <= due)
            }
            _ if time::OffsetDateTime::now_utc() > due => Some(false),
            _ => None,
        }
    };
    Ok(timely)
}

pub(super) async fn answer<W>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    leg: LegWire,
    workflow: &'static str,
    decision_day: time::Date,
) -> Result<DispatchOutcome, DispatchError>
where
    W: Workflow<State = ModellwechselState, Command = ModellwechselCommand>,
{
    let body: Answer = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let malo = body.malo_id.as_ref();
    let own = own_party(state, if leg.anfrage_pid == 55240 { "LF" } else { "NB" })?;
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(malo)
        .await;
    let identity = super::msb_antworten::select_addressed_order::<W>(
        state,
        malo,
        workflow,
        own,
        body.market_reference.as_ref(),
        |current| open_request(current, malo),
    )
    .await?;
    if body.code == "A99"
        && decision_day >= mako_pruefung::emob::codes::A99_NUTZUNGSMOEGLICHKEIT_ENDE
    {
        return Err(DispatchError::InvalidPayload(
            "the Modell-2 A99 usage period ends on 2027-04-01 (EBD 4.3, chapter 17)".into(),
        ));
    }
    let mut answer = crate::orchestrator::adapters::emob::resolve_answer(
        leg.anfrage_pid,
        &body.codelist,
        &body.code,
        body.explanation,
        body.ngz.map(|id| id.to_string()),
    )
    .map_err(DispatchError::InvalidPayload)?;
    if leg.anfrage_pid == 55238 {
        let process = mako_engine::process::Process::<W, _>::from_identity(
            Arc::clone(&state.store),
            identity.clone(),
        );
        let registration = open_request(&process.state().await?, malo)
            .ok_or_else(|| DispatchError::InvalidPayload("registration is closed".into()))?;
        check_registration_decision(state, &registration, malo, &answer).await?;
    }
    let registration_confirmed = leg.anfrage_pid == 55238 && answer.zustimmung;
    if registration_confirmed != body.metering.is_some()
        || registration_confirmed != answer.zp_ngz.is_some()
    {
        return Err(DispatchError::InvalidPayload(
            "only a registration confirmation carries metering and ngz".into(),
        ));
    }
    if let Some(metering) = body.metering {
        answer.metering_blocks = metering.blocks(malo)?;
    }
    let cmd = ModellwechselCommand::SendAntwort {
        antwort: Box::new(answer),
    };
    dispatch_to_identity_in_version::<W, _>(state, identity, |current, fv| {
        let out = W::handle(current, cmd.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
        Ok(cmd)
    })
    .await
}
