//! NB generation assignments, GPKE Teil 2 chapters 2.4.2.3–5, pp. 44–53.

use super::*;
use edi_energy::EdiEnergyMessage as _;
use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef};
use mako_gpke::generation_assignment::{
    Announcement, Command, PreviousSupplier, WORKFLOW_NAME, WorkflowNb,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Opening {
    nachricht: String,
    notice_reason: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Silence {
    nachricht: String,
}

fn invalid(message: impl Into<String>) -> DispatchError {
    DispatchError::InvalidPayload(message.into())
}

fn announcement(wire: String, on: time::Date) -> Result<Announcement, DispatchError> {
    let bad = || {
        invalid("expected one complete, profile-valid 55607 business message for case 2, 3 or 4")
    };
    let profile = edi_energy::ReleaseRegistry::global()
        .profile_for_date_and_track(
            edi_energy::MessageType::Utilmd,
            on,
            edi_energy::ReleaseTrack::Strom,
        )
        .ok_or_else(bad)?;
    let seg = edifact::from_bytes(wire.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| bad())?;
    if seg
        .first()
        .is_none_or(|s| s.tag != "UNH" || s.component_str(1, 4) != Some(profile.release().as_str()))
        || seg.last().is_none_or(|s| s.tag != "UNT")
        || seg
            .iter()
            .filter(|s| matches!(s.tag.as_ref(), "UNB" | "UNH" | "UNT" | "UNZ"))
            .count()
            != 2
        || profile
            .validate(&seg, edi_energy::Pruefidentifikator::new(55_607).ok())
            .iter()
            .any(edi_energy::profile::validate::bars_sending)
    {
        return Err(bad());
    }
    drop(seg);
    let msg = edi_energy::parse(wire.as_bytes()).map_err(|_| bad())?;
    let edi_energy::AnyMessage::Utilmd(u) = &msg else {
        return Err(bad());
    };
    let [tx] = u.transactions() else {
        return Err(bad());
    };
    if !matches!(msg.detect_pruefidentifikator(),Ok(p) if p.as_u32()==55_607) {
        return Err(bad());
    }
    let mut refs = tx.references.iter().filter(|r| r.qualifier == "TN");
    let original = refs
        .next()
        .and_then(|r| r.reference.as_deref())
        .filter(|r| !r.is_empty());
    if refs.next().is_some()
        || !matches!(
            (u.bgm().map(|b| b.document_code.as_str()), original),
            (Some("E01"), None) | (Some("Z89"), Some(_))
        )
    {
        return Err(bad());
    }
    let case = tx
        .transaktionsgrund()
        .filter(|g| g.grund == "E03")
        .and_then(|g| g.ergaenzung)
        .filter(|v| matches!(v.as_str(), "ZW9" | "ZX0" | "ZX1"))
        .ok_or_else(bad)?;
    let malo = tx.marktlokation().ok_or_else(bad)?;
    if malo.parse::<rubo4e::identifiers::MaloId>().is_err()
        || tx
            .tranche()
            .is_some_and(|id| id.parse::<rubo4e::identifiers::MaloId>().is_err())
    {
        return Err(bad());
    }
    let dtm = tx
        .dtm
        .iter()
        .find(|d| d.qualifier == "92" && d.format.as_deref() == Some("303"))
        .ok_or_else(bad)?;
    let day = crate::orchestrator::adapters::prozesstag(Some(dtm), mako_fristen::Sparte::Strom)?
        .ok_or_else(bad)?;
    let end = crate::orchestrator::adapters::prozesstag(
        tx.dtm.iter().find(|d| d.qualifier == "93"),
        mako_fristen::Sparte::Strom,
    )?
    .as_deref()
    .map(super::eog_stammdaten::stichtag)
    .transpose()?;
    if !matches!(
        (
            end.is_some(),
            tx.transaktionsgrund().and_then(|g| g.befristet).as_deref()
        ),
        (false, None) | (true, Some("E03"))
    ) {
        return Err(bad());
    }
    Ok(Announcement {
        nb: MarktpartnerCode::new(msg.nad_sender().ok_or_else(bad)?),
        lfn: MarktpartnerCode::new(msg.nad_receiver().ok_or_else(bad)?),
        malo: MaLo::new(malo),
        tranche: tx.tranche().map(MaLo::new),
        case,
        original: original.map(MessageRef::new),
        reference: MessageRef::new(tx.vorgangsnummer().ok_or_else(bad)?),
        start: super::eog_stammdaten::stichtag(&day)?,
        end,
        wire,
    })
}

pub(crate) fn key(nb: &str, lfn: &str, reference: &str) -> String {
    format!("gpke-generation:{nb}:{lfn}:{reference}")
}

pub(super) async fn open(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: Opening =
        serde_json::from_value(payload.clone()).map_err(|e| invalid(e.to_string()))?;
    let now = time::OffsetDateTime::now_utc();
    let message = announcement(body.nachricht, mako_fristen::berlin_date(now))?;
    if message.nb.as_str() != state.own_mp_id(&["NB"], "")? {
        return Err(invalid("the 55607 must name the configured NB"));
    }
    let key = key(
        message.nb.as_str(),
        message.lfn.as_str(),
        message.reference.as_str(),
    );
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&key)
        .await;
    match find_identity(state, &key, WORKFLOW_NAME).await {
        Ok(id) => {
            let process = mako_engine::process::Process::<WorkflowNb, _>::from_identity(
                Arc::clone(&state.store),
                id.clone(),
            );
            let prior = process.state().await?;
            if prior
                .announcement
                .as_ref()
                .is_none_or(|old| old.wire != message.wire)
                || prior.reason != body.notice_reason
            {
                return Err(invalid(
                    "the announcement reference already identifies a different decision",
                ));
            }
            return Ok(DispatchOutcome::Dispatched {
                process_id: id.process_id,
            });
        }
        Err(DispatchError::ProcessNotFound { .. }) => {}
        Err(other) => return Err(other),
    }
    let client = state.marktd_client.as_ref().ok_or_else(|| {
        DispatchError::MarktdUnavailable(
            "marktd must resolve confirmed generation assignments".into(),
        )
    })?;
    let supply = client
        .get_versorgung(message.malo.as_str())
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
        .filter(|r| {
            r.nb_mp_id == message.nb.as_str() && r.malo_id.as_ref() == message.malo.as_str()
        })
        .ok_or_else(|| invalid("missing supply record for the announcing NB and MaLo"))?;
    let incumbents = incumbents(&message, &supply)?;
    let version = latest_format_version();
    let command = Command::Announce {
        message,
        incumbents,
        reason: body.notice_reason,
        now,
    };
    use mako_engine::workflow::Workflow as _;
    let output = WorkflowNb::handle(&Default::default(), command.clone())
        .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(state, &version, &output.outbox)?;
    let process_id = spawn_process::<WorkflowNb>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(WORKFLOW_NAME, version),
        command,
        &[],
        &[&key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

fn incumbents(
    m: &Announcement,
    supply: &mako_markt::repository::VersorgungsStatusRecord,
) -> Result<Vec<PreviousSupplier>, DispatchError> {
    let mut list = Vec::new();
    for z in supply.aktive_am(m.start) {
        if m.tranche
            .as_ref()
            .is_some_and(|id| Some(id.as_str()) != z.tranche_id.as_deref())
        {
            continue;
        }
        if z.zuordnungsbeginn.is_none() {
            return Err(invalid("undated incumbent assignment"));
        }
        let Some(id) = z.tranche_id.as_deref() else {
            if z.prozent != rust_decimal::Decimal::ONE_HUNDRED {
                return Err(invalid("partial incumbent assignment lacks a Tranche"));
            }
            continue;
        };
        if supply.named_tranche_on(id, m.start).is_none()
            || id.parse::<rubo4e::identifiers::MaloId>().is_err()
            || rubo4e::identifiers::MarktpartnerId::new(z.lf_mp_id.as_str()).is_err()
        {
            return Err(invalid(
                "ambiguous Tranche or invalid assignment identifiers",
            ));
        }
        if z.lf_mp_id != m.lfn.as_str() {
            list.push(PreviousSupplier {
                tranche: MaLo::new(id),
                supplier: MarktpartnerCode::new(z.lf_mp_id.clone()),
            });
        }
    }
    if let Some(tranche) = &m.tranche
        && supply.named_tranche_on(tranche.as_str(), m.start).is_none()
    {
        return Err(invalid("no confirmed assignment for announced Tranche"));
    }
    Ok(list)
}

pub(super) async fn silence(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: Silence =
        serde_json::from_value(payload.clone()).map_err(|e| invalid(e.to_string()))?;
    let raw = edi_energy::parse(body.nachricht.as_bytes()).map_err(|e| invalid(e.to_string()))?;
    let edi_energy::AnyMessage::Utilmd(u) = &raw else {
        return Err(invalid("expected step-3 UTILMD"));
    };
    let [tx] = u.transactions() else {
        return Err(invalid("expected one assignment"));
    };
    let original = tx
        .references
        .iter()
        .find(|r| r.qualifier == "TN")
        .and_then(|r| r.reference.as_deref())
        .ok_or_else(|| invalid("step 3 requires the original RFF+TN"))?;
    let nb = state.own_mp_id(&["NB"], "")?;
    if raw.nad_sender() != Some(nb.as_str()) {
        return Err(invalid("the step-3 assignment must name the configured NB"));
    }
    let key = key(
        &nb,
        raw.nad_receiver().ok_or_else(|| invalid("missing LFN"))?,
        original,
    );
    dispatch_to_process_in_version::<WorkflowNb, _>(state, &key, WORKFLOW_NAME, |current, fv| {
        let message = announcement(
            body.nachricht,
            fv.date()
                .ok_or_else(|| invalid("unknown process edition"))?,
        )?;
        let command = Command::AssignOnSilence {
            message,
            now: time::OffsetDateTime::now_utc(),
        };
        use mako_engine::workflow::Workflow as _;
        let output = WorkflowNb::handle(current, command.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &output.outbox)?;
        Ok(command)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use edi_energy::profile::SkeletonParties;

    #[test]
    fn only_a_dated_unambiguous_confirmed_tranche_identifies_the_recipient() {
        let tranche = "51238696012";
        let parent = "51238696781";
        let m = Announcement {
            nb: MarktpartnerCode::new("9900357000004"),
            lfn: MarktpartnerCode::new("9905550000005"),
            malo: MaLo::new(parent),
            tranche: Some(MaLo::new(tranche)),
            case: "ZX1".into(),
            reference: MessageRef::new("OPEN"),
            original: None,
            start: time::macros::date!(2026 - 10 - 01),
            end: None,
            wire: String::new(),
        };
        let row = serde_json::json!({"tranche_id":tranche,"lf_mp_id":"9900204000001","status":"Aktiv","prozent":"50","zuordnungsbeginn":"2025-01-01"});
        let resolve = |m: &Announcement, rows: Vec<serde_json::Value>| {
            let supply = serde_json::from_value(serde_json::json!({
                "malo_id":parent, "nb_mp_id":m.nb.as_str(), "lieferstatus":"Beliefert",
                "updated_at":"2026-10-01T00:00:00Z", "version":1, "zuordnungen":rows
            }))
            .unwrap();
            incumbents(m, &supply)
        };
        assert_eq!(resolve(&m, vec![row.clone()]).unwrap().len(), 1);
        assert!(resolve(&m, vec![row.clone(), row.clone()]).is_err());
        for (field, invalid) in [
            ("zuordnungsbeginn", serde_json::Value::Null),
            ("zuordnungsbeginn", serde_json::json!("2026-10-02")),
            ("status", serde_json::json!("Angekuendigt")),
            ("lf_mp_id", serde_json::json!("invalid")),
            ("tranche_id", serde_json::json!(parent)),
        ] {
            let mut changed = row.clone();
            changed[field] = invalid;
            assert!(resolve(&m, vec![changed]).is_err(), "{field}");
        }
        let mut partial = row;
        partial["tranche_id"] = serde_json::Value::Null;
        assert!(resolve(&Announcement { tranche: None, ..m }, vec![partial]).is_err());
    }

    #[test]
    fn both_55607_steps_validate_in_each_published_case_and_edition() {
        for profile in edi_energy::ReleaseRegistry::global()
            .profiles_for(edi_energy::MessageType::Utilmd)
            .filter(|p| p.anwendungsfall(55_607).is_some())
        {
            let parties = SkeletonParties {
                sender: "9900357000004".into(),
                receiver: "9900123456789".into(),
            };
            let bytes = profile
                .skeleton_interchange(profile.anwendungsfall(55_607).unwrap(), &parties)
                .unwrap();
            let wire = String::from_utf8(bytes).unwrap();
            let (_, body) = wire.split_once("UNH").unwrap();
            let (body, _) = body.split_once("UNZ").unwrap();
            let on = profile.valid_from().unwrap();
            for case in ["ZW9", "ZX0", "ZX1"] {
                let mut wire = format!("UNH{body}").replace("+ZW8'", &format!("+{case}'"));
                if case == "ZX1" {
                    wire = wire
                        .replace("LOC+Z17", "LOC+Z21+51238696012'LOC+Z17")
                        .replace("SEQ+ZF3", "SEQ+Z15'QTY+11:50:P1'CCI+Z37++ZD1'SEQ+ZF3");
                }
                let reset_count = |wire: &str| {
                    let (prefix, end) = wire.rsplit_once("UNT+").unwrap();
                    let (_, reference) = end.split_once('+').unwrap();
                    let count = edifact::from_bytes(wire.as_bytes())
                        .try_fold(0, |count, segment| segment.map(|_| count + 1))
                        .unwrap();
                    format!("{prefix}UNT+{count}+{reference}")
                };
                let wire = reset_count(&wire);
                let m = announcement(wire.clone(), on)
                    .unwrap_or_else(|e| panic!("{case} {}: {e:?}", profile.release()));
                assert_eq!(m.case, case);
                assert!(m.original.is_none());
                assert_eq!(m.tranche.is_some(), case == "ZX1");
                assert!(
                    announcement(wire.replace("BGM+E01", "BGM+Z89"), on).is_err(),
                    "step 3 needs its original TN"
                );
                let step = reset_count(
                    &wire
                        .replace("BGM+E01", "BGM+Z89")
                        .replace("RFF+Z13:55607'", "RFF+Z13:55607'RFF+TN:ANN?'OUNCE'"),
                );
                let second = announcement(step.clone(), on)
                    .unwrap_or_else(|e| panic!("{case} step 3 {}: {e:?}", profile.release()));
                assert_eq!(second.original.unwrap().as_str(), "ANN'OUNCE");
                assert!(announcement(format!("{step}{step}"), on).is_err());
            }
        }
    }
}
