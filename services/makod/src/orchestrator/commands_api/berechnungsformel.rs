//! Record trusted NB formula obligations and send the frozen UTILTS 25001 to their MSB.
//! WiM Strom Teil 2 Kap. 2.3.2 Nr. 1–2, p. 18.

use mako_engine::payload::{UtiltsBestandteil, UtiltsPayload, UtiltsZeitraum};
use mako_gpke::berechnungsformel::{
    FORMEL_PID, FormelCommand, FormulaObligation, FormulaOrigin, FrozenFormula,
    GpkeBerechnungsformelWorkflow, WORKFLOW_NAME,
};

use super::*;

/// The Verwendungszeitraum the formula is sent for — one, from its validity.
const ZEITRAUM: u32 = 1;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    obligation_id: mako_engine::ids::FormulaObligationId,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FrozenObligation {
    origin_id: mako_engine::ids::EventId,
    origin: FormulaOrigin,
    #[serde(with = "time::serde::rfc3339")]
    anchor: time::OffsetDateTime,
    msb_mp_id: String,
    formula: Formel,
}

/// edmd's `GET /api/v1/virtual/{id}/berechnungsformel` answer.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Formel {
    virtual_malo_id: String,
    gueltig_ab: Option<String>,
    gueltig_bis: Option<String>,
    status: String,
    ergebnis_schritt: u32,
    bestandteile: Vec<Bestandteil>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Bestandteil {
    schritt: u32,
    operator: String,
    messlokation: Option<String>,
    schritt_ref: Option<u32>,
    richtung: Option<String>,
    verlust_trafo: Option<String>,
    verlust_leitung: Option<String>,
    aufteilung: Option<String>,
}

pub(super) fn cmd_formula_record<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        let body: Body = serde_json::from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let key = format!("formula-obligation:{}", body.obligation_id);
        let _guard = crate::ingest_dispatcher::business_key_locks()
            .acquire(&key)
            .await;
        match find_identity(state, &key, WORKFLOW_NAME).await {
            Ok(id) => {
                return Ok(DispatchOutcome::Dispatched {
                    process_id: id.process_id,
                });
            }
            Err(DispatchError::ProcessNotFound { .. }) => {}
            Err(other) => return Err(other),
        }
        let client = state.marktd_client.as_ref().ok_or_else(|| {
            DispatchError::MarktdUnavailable("marktd must resolve formula obligations".into())
        })?;
        let origin = client
            .formula_obligation(body.obligation_id.as_uuid())
            .await
            .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
            .ok_or_else(|| DispatchError::InvalidPayload("unknown formula obligation".into()))?;
        let origin: FrozenObligation = serde_json::from_value(origin)
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let mut formula = utilts(&origin.formula, body.obligation_id.as_uuid())?;
        let nb = state.parties.mp_id_for_role("NB").ok_or_else(|| {
            DispatchError::InvalidPayload("the formula requires a configured NB".into())
        })?;
        formula.sender = Some(nb.into());
        let reference = mako_gpke::berechnungsformel::issued_formula_key(
            nb,
            &origin.msb_mp_id,
            &formula.vorgangsnummer,
        );
        formula.receiver = Some(origin.msb_mp_id);
        let formula = FrozenFormula::new(&formula)
            .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
        let process_id = spawn_process::<GpkeBerechnungsformelWorkflow>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(WORKFLOW_NAME, latest_format_version()),
            FormelCommand::Record(Box::new(FormulaObligation {
                obligation_id: body.obligation_id,
                origin_id: origin.origin_id,
                origin: origin.origin,
                anchor: origin.anchor,
                formula,
            })),
            &[],
            &[&key, &reference],
        )
        .await?;
        Ok(DispatchOutcome::Spawned { process_id })
    })
}

pub(super) fn cmd_gpke_berechnungsformel_senden<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    use mako_engine::workflow::Workflow as _;
    Box::pin(async move {
        let body: Body = serde_json::from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let key = format!("formula-obligation:{}", body.obligation_id);
        dispatch_to_process_in_version::<GpkeBerechnungsformelWorkflow, _>(
            state,
            &key,
            WORKFLOW_NAME,
            |current, fv| {
                let cmd = FormelCommand::SendFormel {
                    sent_at: time::OffsetDateTime::now_utc(),
                };
                let output = GpkeBerechnungsformelWorkflow::handle(current, cmd.clone())
                    .map_err(|e| DispatchError::Engine(e.into()))?;
                super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &output.outbox)?;
                Ok(cmd)
            },
        )
        .await
    })
}

/// edmd's formula as the 25001 Vorgang: one Verwendungszeitraum from its
/// validity, every Bestandteil in it.
///
/// # Errors
///
/// [`DispatchError::InvalidPayload`] for a formula without a validity start,
/// or with a date that is no calendar date.
fn utilts(f: &Formel, id: uuid::Uuid) -> Result<UtiltsPayload, DispatchError> {
    let instant = |raw: &str| -> Result<String, DispatchError> {
        let tag = super::eog_stammdaten::stichtag(raw)?;
        let t = mako_fristen::berlin_midnight(tag);
        Ok(format!(
            "{:04}{:02}{:02}{:02}{:02}",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute()
        ))
    };
    let ab = f.gueltig_ab.as_deref().ok_or_else(|| {
        DispatchError::InvalidPayload(
            "formel.gueltig_ab — the Berechnungsformel's Verwendungszeitraum needs its start \
             (SG6 DTM+Z25)"
                .to_owned(),
        )
    })?;
    Ok(UtiltsPayload {
        pid: FORMEL_PID,
        // `BF` + 32 hex digits: 34 characters, inside IDE DE 7402's 35.
        vorgangsnummer: format!("BF{}", id.simple()),
        lokation: Some(f.virtual_malo_id.clone()),
        zeitraeume: vec![UtiltsZeitraum {
            id: ZEITRAUM,
            ab: instant(ab)?,
            bis: f.gueltig_bis.as_deref().map(instant).transpose()?,
            status: f.status.clone(),
            ergebnis_schritt: (f.status == "Z33").then_some(f.ergebnis_schritt),
        }],
        bestandteile: if f.status == "Z33" {
            f.bestandteile
                .iter()
                .map(|b| UtiltsBestandteil {
                    schritt: b.schritt,
                    zeitraum_id: ZEITRAUM,
                    operator: b.operator.clone(),
                    messlokation: b.messlokation.clone(),
                    schritt_ref: b.schritt_ref,
                    richtung: b.richtung.clone(),
                    verlust_trafo: b.verlust_trafo.clone(),
                    verlust_leitung: b.verlust_leitung.clone(),
                    aufteilung: b.aufteilung.clone(),
                })
                .collect()
        } else {
            Vec::new()
        },
        ..UtiltsPayload::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_engine::ids::TenantId;
    use mako_engine::workflow::Workflow as _;

    /// edmd's answer for a Summenmessung of two Messlokationen — exactly what
    /// `GET /api/v1/virtual/{id}/berechnungsformel` serves.
    fn edmd() -> serde_json::Value {
        serde_json::json!({
            "virtual_malo_id": "51238696012",
            "gueltig_ab": "2026-10-15",
            "gueltig_bis": null,
            "status": "Z33",
            "ergebnis_schritt": 1,
            "bestandteile": [
                { "schritt": 1, "operator": "Z69", "messlokation": "DE0000011000000000000000012345678", "richtung": "Z71" },
                { "schritt": 1, "operator": "Z69", "messlokation": "DE0000011000000000000000087654321", "richtung": "Z71" }
            ]
        })
    }

    #[tokio::test]
    async fn the_formula_doors_replay_the_same_obligation_and_only_send_once() {
        use axum::{Router, routing::get};
        let now = time::OffsetDateTime::now_utc();
        let mut state = super::super::invoic_stellen_tests::nb_state().await;
        state.parties = Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[crate::core::config::PartyConfig {
                mp_id: "9900259000001".into(),
                roles: vec!["NB".into()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        );
        let reply = serde_json::json!({
            "origin_id":uuid::Uuid::new_v4(),"origin":"formula_change",
            "anchor":now.format(&time::format_description::well_known::Rfc3339).unwrap(),
            "msb_mp_id":"9900259000002","formula":edmd(),
        });
        let app = Router::new().route(
            "/api/v1/formula-obligations/{id}",
            get(move || async move { axum::Json(reply) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        state.marktd_client = Some(Arc::new(mako_markt::marktd_client::MarktdClient::new(
            format!("http://{addr}"),
            secrecy::SecretString::from("test-key"),
            reqwest::Client::new(),
        )));
        let id = uuid::Uuid::new_v4();
        let mut body = serde_json::json!({"obligation_id":id,"anchor":"2026-10-12T12:00:00Z"});
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "gpke.berechnungsformel.erfassen",
                &body
            )
            .await
            .is_err()
        );
        body.as_object_mut().unwrap().remove("anchor");
        let spawned = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.berechnungsformel.erfassen",
            &body,
        )
        .await
        .unwrap();
        let DispatchOutcome::Spawned { process_id } = spawned else {
            panic!("expected new process")
        };
        let again = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.berechnungsformel.erfassen",
            &body,
        )
        .await
        .unwrap();
        assert!(matches!(again,DispatchOutcome::Dispatched{process_id:found} if found==process_id));
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.berechnungsformel.senden",
            &body,
        )
        .await
        .unwrap();
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "gpke.berechnungsformel.senden",
                &body
            )
            .await
            .is_err()
        );
        use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
        use mako_engine::outbox::OutboxStore as _;
        let issued = state
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.message_type.as_ref() == "UTILTS" && m.process_id == process_id)
            .unwrap();
        let original = issued.payload["vorgangsnummer"].as_str().unwrap();
        let answer = edi_energy::builders::UtiltsBuilder::new(edi_energy::Release::new("1.1e"))
            .sender("9900259000002")
            .receiver("9900259000001")
            .message_ref("ANSWER")
            .document_date("202612011200")
            .add_vorgang(
                edi_energy::builders::UtiltsVorgang::new("REPLY", 25010)
                    .antwort("A12", 1)
                    .ref_transaction(original),
            )
            .serialize()
            .unwrap();
        let answer = String::from_utf8(answer).unwrap();
        let reference = format!("RFF+TN:{original}'");
        let other_reason = answer.replace("A12:E_0218", "A99:E_0218");
        let with_remark = other_reason.replace("RFF+Z13", "FTX+ACB++1+Falsche Summanden'RFF+Z13");
        let other = edi_energy::parse(with_remark.as_bytes()).unwrap();
        assert!(crate::adapters::ahb_verdict(&other).0);
        let edi_energy::AnyMessage::Utilts(other) = other else {
            unreachable!()
        };
        assert_eq!(other.formula_answer().unwrap().periods, [("A99", 1)]);
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        );
        for wire in [
            answer.replace("9900259000002", "9908888000001"),
            answer.replace("9900259000001", "9908888000001"),
            answer.replace(original, "ANOTHER"),
            answer.replace("BGM+Z36", "BGM+Z55"),
            answer.replace(&reference, &format!("{reference}{reference}")),
            answer
                .replace(&reference, "")
                .replace("IDE+24+REPLY", &format!("{reference}IDE+24+REPLY")),
            answer.replace("E_0218", "E_0408"),
            other_reason,
            with_remark.replace("FTX+ACB++1+", "FTX+ACB++2+"),
            with_remark.replace("FTX+ACB++1+", "FTX+ACB++1+Kommentar'FTX+ACB++1+"),
            answer.replace("::1'", "::2'"),
            answer.replace("RFF+Z13", "STS+E01++A12:E_0218::1'RFF+Z13"),
            answer.replace("RFF+Z13", "STS+E01++A12:E_0408::2'RFF+Z13"),
            answer.replace("RFF+Z13", "IDE+24+SECOND'RFF+Z13"),
            answer.replace("RFF+Z13", "NAD+MS+9900259000002::293'RFF+Z13"),
        ] {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let outcome = dispatcher.dispatch(&msg, WORKFLOW_NAME, 25010, now).await;
            assert!(
                !matches!(outcome, Ok(IngestOutcome::Dispatched { .. })),
                "{wire}: {outcome:?}"
            );
        }
        let msg = edi_energy::parse(answer.as_bytes()).unwrap();
        let (valid, issues) = crate::adapters::ahb_verdict(&msg);
        assert!(valid, "{answer}: {issues:?}");
        let outcome = dispatcher
            .dispatch(&msg, WORKFLOW_NAME, 25010, now)
            .await
            .unwrap();
        assert!(
            matches!(outcome,IngestOutcome::Dispatched {process_id:matched,..} if matched==process_id),
            "{answer}: {outcome:?}"
        );
    }

    /// The formula edmd serves becomes a 25001 the pre-send gate passes.
    #[test]
    fn edmds_formula_becomes_a_25001_its_profile_accepts() {
        let formel: Formel = serde_json::from_value(edmd()).expect("edmd's shape");
        let payload = utilts(&formel, uuid::Uuid::nil()).expect("complete");
        assert_eq!(
            payload.zeitraeume[0].ab, "202610142200",
            "the Berlin day begins at 22:00 UTC in summer"
        );
        let mut payload = payload;
        payload.sender = Some("9900259000001".into());
        payload.receiver = Some("9900259000002".into());
        let anchor = time::macros::datetime!(2026-10-12 10:00 UTC);
        let owed = mako_gpke::berechnungsformel::FormelState::Owed(Box::new(FormulaObligation {
            obligation_id: mako_engine::ids::FormulaObligationId::new(),
            origin_id: mako_engine::ids::EventId::new(),
            origin: FormulaOrigin::FormulaChange,
            anchor,
            formula: FrozenFormula::new(&payload).unwrap(),
        }));
        let out = GpkeBerechnungsformelWorkflow::handle(
            &owed,
            FormelCommand::SendFormel { sent_at: anchor },
        )
        .expect("sends");
        let pending = &out.outbox[0];
        let mut msg = mako_engine::outbox::OutboxMessage::new(
            mako_engine::ids::StreamId::new("process/test"),
            mako_engine::ids::ProcessId::new(),
            TenantId::from_tenant("9900259000001"),
            mako_engine::ids::CorrelationId::new(),
            mako_engine::ids::ConversationId::new(),
            mako_engine::ids::EventId::new(),
            pending.message_type.clone(),
            pending.recipient.clone(),
            pending.payload.clone(),
        );
        msg.format_version = Some(latest_format_version());
        let registry =
            crate::party_registry::MpIdRegistry::from_config(&[crate::core::config::PartyConfig {
                mp_id: "9900259000001".to_owned(),
                roles: vec!["NB".to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .expect("registry");
        let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(&msg, &registry)
            .expect("renders");
        let parsed = edi_energy::parse(&rendered.bytes).expect("parses");
        use edi_energy::EdiEnergyMessage as _;
        let report = parsed
            .validate_on_date(mako_fristen::heute())
            .expect("validates");
        let refusals: Vec<_> = report
            .sending_refusals()
            .map(|f| f.message.clone())
            .collect();
        assert!(refusals.is_empty(), "{refusals:#?}");
    }

    /// A formula without the start of its Zeitraum is refused, not sent.
    #[test]
    fn a_formula_without_its_start_is_refused() {
        let mut v = edmd();
        v["gueltig_ab"] = serde_json::Value::Null;
        let formel: Formel = serde_json::from_value(v).expect("edmd's shape");
        assert!(utilts(&formel, uuid::Uuid::nil()).is_err());
    }
}
