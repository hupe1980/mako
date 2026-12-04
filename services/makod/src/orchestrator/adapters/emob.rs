//! UTILMD 55238–55243, BDEW UTILMD AHB Strom 2.2, chapter 11, pp. 804–816.

use std::any::Any;

use edi_energy::{AnyMessage, EdiEnergyMessage};
use mako_emob::modellwechsel::{EmobAntwort, ModellwechselCommand, Modellwechseldaten};
use mako_emob::{EmobAbmeldungWorkflow, EmobAnmeldungWorkflow, EmobZuordnungsendeWorkflow};
use mako_engine::{
    error::EngineError,
    message_adapter::{AdapterRegistry, FnAdapter},
    types::{MaLo, MarktpartnerCode, MessageRef},
    version::FormatVersion,
    workflow::Workflow,
};

use super::{convert_pid, is_known_fv};

/// The `SG4` facts every Modell-2 leg carries, read once for both directions.
fn daten(msg: &AnyMessage) -> Result<Modellwechseldaten, EngineError> {
    let AnyMessage::Utilmd(u) = msg else {
        return Err(EngineError::Deserialization(
            "Modell-2 adapter: expected UTILMD message".into(),
        ));
    };
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|e| {
            EngineError::Deserialization(format!("Modell-2 adapter: PID detection failed: {e}"))
        })
        .and_then(convert_pid)?;

    let tx = u.transactions();
    let [transaction] = tx else {
        return Err(EngineError::Deserialization(
            "Modell 2 requires one SG4 transaction".into(),
        ));
    };

    // `DTM+92` on the Anmeldung pair, `DTM+93` on the four that end something
    // (UTILMD AHB Strom 2.2 Kap. 11). `DTM+158`/`DTM+159` carry the same value
    // by Bedingung `[317]`, so either answers the question when the first is
    // absent — a Modellwechseltermin read as `""` would ride the answer back.
    use edi_energy::utilmd_codes::dtm;
    let qualifiers: [&str; 2] = match pid.as_u32() {
        55_238 | 55_239 => [dtm::BEGINN_ZUM, dtm::BILANZIERUNGSBEGINN],
        _ => [dtm::ENDE_ZUM, dtm::BILANZIERUNGSENDE],
    };
    let process_date = super::prozesstag(
        qualifiers
            .iter()
            .find_map(|q| super::sg4_dtm(Some(transaction), q)),
        super::utilmd_sparte(u),
    )?
    .unwrap_or_default();

    let ngz = transaction
        .location(edi_energy::Lokationstyp::MabisZaehlpunkt)
        .map(mako_mabis::MabisZaehlpunktId::new)
        .transpose()
        .map_err(|e| EngineError::Deserialization(e.to_string()))?;
    Ok(Modellwechseldaten {
        balancing_area: None,
        ngz,
        // `SG5 LOC+Z16` explicitly. Modell 2 is Strom-only and the 55239
        // carries a `Z15` in the same SG5, so the „first Lokation of any type"
        // reading is one wire-order change away from keying the process on a
        // Zählpunktbezeichnung.
        malo: MaLo::new(transaction.marktlokation().unwrap_or("")),
        sender: MarktpartnerCode::new(u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or("")),
        receiver: MarktpartnerCode::new(
            u.receiver()
                .and_then(|n| n.party_id.as_deref())
                .unwrap_or(""),
        ),
        process_date,
        pruefidentifikator: pid,
        // `SG4 IDE+24` DE 7402. The answer has to echo it in `SG4 RFF+TN`, and
        // it is the only thing that ties the two messages together.
        document_number: u
            .bgm()
            .and_then(|b| b.document_id.clone())
            .ok_or_else(|| EngineError::Deserialization("Modell 2 requires BGM DE1004".into()))?,
        vorgangsnummer: transaction
            .vorgangsnummer()
            .ok_or_else(|| EngineError::Deserialization("Modell 2 requires SG4 IDE DE7402".into()))?
            .to_owned(),
        received_digest: Some(super::message_content_digest(u.assoc_code(), u.segments())?),
    })
}

/// Build the request-side registry for one leg.
fn anfrage_registry<W>() -> AdapterRegistry<W>
where
    W: Workflow<Command = ModellwechselCommand> + 'static,
{
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for the Modell-2 adapter".into())
            })?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            Ok(ModellwechselCommand::ReceiveAnfrage {
                data: Box::new(daten(msg)?),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Resolve STS+E01 against the codelists published for this leg (UTILMD AHB Strom 2.2 ch. 11).
pub(crate) fn resolve_answer(
    request_pid: u32,
    tree: &str,
    code: &str,
    remark: Option<String>,
    ngz: Option<String>,
) -> Result<EmobAntwort, String> {
    let agreement = mako_pruefung::emob::antwort_pid(request_pid)
        .filter(|(_, trees)| trees.contains(&tree))
        .and_then(|_| mako_pruefung::emob::codes::lookup(tree, code))
        .and_then(|entry| entry.ist_zustimmung())
        .ok_or_else(|| format!("invalid STS+E01 {code}:{tree} for request {request_pid}"))?;
    let answer = EmobAntwort {
        received_at: None,
        metering_blocks: Vec::new(),
        received_digest: None,
        antwort_code: code.to_owned(),
        codeliste: tree.to_owned(),
        zustimmung: agreement,
        bemerkung: remark,
        zp_ngz: ngz,
    };
    if answer.fehlende_bemerkung() {
        return Err("A99 requires an explanation in FTX+ACB".into());
    }
    if request_pid == 55238
        && agreement
        && answer
            .zp_ngz
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err("a 55239 confirmation requires the NGZ metering point in LOC+Z15".into());
    }
    if let Some(id) = &answer.zp_ngz {
        mako_mabis::MabisZaehlpunktId::new(id).map_err(|e| e.to_string())?;
    }
    Ok(answer)
}

fn antwort_registry<W>(request_pid: u32) -> AdapterRegistry<W>
where
    W: Workflow<Command = ModellwechselCommand> + 'static,
{
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(is_known_fv, move |raw: &dyn Any, _| {
        let Some(AnyMessage::Utilmd(msg)) = raw.downcast_ref::<AnyMessage>() else {
            return Err(EngineError::Deserialization(
                "Modell 2 requires UTILMD".into(),
            ));
        };
        let [transaction] = msg.transactions() else {
            return Err(EngineError::Deserialization(
                "Modell 2 requires one SG4".into(),
            ));
        };
        if transaction
            .sts
            .iter()
            .filter(|s| s.category.as_deref() == Some("E01"))
            .count()
            != 1
        {
            return Err(EngineError::Deserialization(
                "Modell 2 requires one unambiguous STS+E01 decision".into(),
            ));
        }
        let status = transaction
            .antwort()
            .ok_or_else(|| EngineError::Deserialization("missing STS+E01".into()))?;
        let mut answer = resolve_answer(
            request_pid,
            status.codeliste.as_deref().unwrap_or(""),
            &status.code,
            transaction
                .ftx
                .iter()
                .find(|f| f.qualifier == "ACB")
                .and_then(|f| f.text.clone()),
            transaction
                .location(edi_energy::Lokationstyp::MabisZaehlpunkt)
                .map(str::to_owned),
        )
        .map_err(EngineError::Deserialization)?;
        if answer.zustimmung
            && (transaction.marktlokation().is_none()
                || (request_pid == 55242 && answer.zp_ngz.is_none()))
        {
            return Err(EngineError::Deserialization(
                "Modell 2 confirmation is missing its location".into(),
            ));
        }
        answer.received_digest = Some(super::message_content_digest(
            msg.assoc_code(),
            msg.segments(),
        )?);
        Ok(ModellwechselCommand::ReceiveAntwort {
            message_ref: MessageRef::new(msg.message_ref()),
            antwort: Box::new(answer),
        })
    }));
    registry
}

/// UTILMD 55238 — Anmeldung in Modell 2, inbound at the VNB.
#[must_use]
pub fn emob_anmeldung_registry() -> AdapterRegistry<EmobAnmeldungWorkflow> {
    anfrage_registry()
}

/// UTILMD 55239 — the VNB's answer, inbound at the LPB.
#[must_use]
pub fn emob_anmeldung_antwort_registry() -> AdapterRegistry<EmobAnmeldungWorkflow> {
    antwort_registry(55238)
}

/// UTILMD 55240 — Beendigung der Zuordnung, inbound at the LF.
#[must_use]
pub fn emob_zuordnungsende_registry() -> AdapterRegistry<EmobZuordnungsendeWorkflow> {
    anfrage_registry()
}

/// UTILMD 55241 — the LF's answer, inbound at the VNB. Resolved against `E_0511`.
#[must_use]
pub fn emob_zuordnungsende_antwort_registry() -> AdapterRegistry<EmobZuordnungsendeWorkflow> {
    antwort_registry(55240)
}

/// UTILMD 55242 — Abmeldung aus dem Modell 2, inbound at the VNB.
#[must_use]
pub fn emob_abmeldung_registry() -> AdapterRegistry<EmobAbmeldungWorkflow> {
    anfrage_registry()
}

/// UTILMD 55243 — the VNB's answer, inbound at the LPB. Resolved against `E_0512`.
#[must_use]
pub fn emob_abmeldung_antwort_registry() -> AdapterRegistry<EmobAbmeldungWorkflow> {
    antwort_registry(55242)
}
