//! The projection function: one `de.mako.engine.*` CloudEvent into one
//! [`ProcessProjection`] row.
//!
//! The webhook calls it once per delivery and [`super::rebuild`] calls it once
//! per replayed event, so a live row and a rebuilt row are the output of one
//! function over the same input.

use std::collections::HashSet;
use std::sync::Arc;

use time::OffsetDateTime;
use tracing::{debug, info};
use uuid::Uuid;

use crate::obs::{
    domain::{AnswerContext, DeadlineRisk, ProcessProjection, ProcessState},
    error::ObsError,
    pg::PgProcessProjectionRepository,
};

/// What the projection needs to know about the deployment.
#[derive(Clone)]
pub struct ObsState {
    pub repo: PgProcessProjectionRepository,
    /// Tenant identifier — data-isolation key written to every projection row,
    /// and the Cedar `resource_tenant` of every read.
    pub tenant: String,
    /// All operator MP-IDs for § 7a Abs. 5 EnWG `initiator_is_affiliate` detection.
    ///
    /// Tested against the Lieferant on the processes the network arm answers.
    /// That set is derived from the Antwortfrist table rather than from a
    /// literal PID list — see `counterparty_is_affiliate`.
    pub verbundene_lieferanten: Arc<HashSet<String>>,
}

/// The outcome of projecting one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Projected {
    /// The event is not one the read model carries — another namespace, a
    /// `de.mako.engine.*` type with no process state, or a subject that is no process id.
    Ignored,
    /// The row for this process was written.
    Upserted,
    /// The row was written and this event ended the process — reached once
    /// per process, however often the ending is redelivered.
    Beendet {
        /// The process's PID.
        pid: u32,
        /// Its most human actor, `None` where no event named one.
        eingriff: Option<mako_engine::envelope::Eingriffsklasse>,
    },
}

pub(crate) fn occurrence_time(event: &serde_json::Value) -> Result<OffsetDateTime, ObsError> {
    event["time"]
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok())
        .ok_or(ObsError::InvalidEventTime)
}

/// Project one CloudEvent into `process_projections`.
///
/// # Errors
///
/// A read or write failure of the projection store. The caller must not
/// acknowledge the event: a lost `process.initiated` leaves no projection and
/// no deadline, and the process can then breach in silence.
pub async fn project(state: &ObsState, event: &serde_json::Value) -> Result<Projected, ObsError> {
    let ce_type = event["type"].as_str().unwrap_or("");

    // Only project de.mako.engine.* events — via the canonical catalog matcher so a
    // `de.mako.engine.*` namespace change stays single-sourced in `mako-events`.
    if !mako_events::matches("de.mako.engine.*", ce_type) {
        debug!(ce_type, "processd obs: non-mako event not projected");
        return Ok(Projected::Ignored);
    }

    let Some(state_val) = ProcessState::from_event(ce_type, &event["data"]) else {
        debug!(
            ce_type,
            "processd obs: mako event type without a process state, skipping"
        );
        return Ok(Projected::Ignored);
    };

    let subject = event["subject"].as_str().unwrap_or("");
    let process_id: Uuid = match subject.parse() {
        Ok(id) => id,
        Err(_) => {
            debug!(
                subject,
                "processd obs: subject is not a valid UUID, skipping"
            );
            return Ok(Projected::Ignored);
        }
    };
    let event_time = occurrence_time(event)?;

    let data = &event["data"];

    // The Stornierung of a Sperr- or Entsperrauftrag runs inside the order's
    // process. Its notices are the queue's and say nothing about the order: projected,
    // they would name 39000 as the process's PID and count its answer as the order's.
    if matches!(
        ce_type,
        mako_events::mako::PROCESS_INITIATED | mako_events::mako::PROCESS_ANSWERED
    ) && data["pid"] == mako_engine::sperrung_nb::STORNIERUNG_PID
    {
        return Ok(Projected::Ignored);
    }

    let pid = mako_service::webhook::event_pid(event)
        .map_err(|_| ObsError::InvalidPid)?
        .unwrap_or(0);
    super::domain::database_pid(pid)?;

    let workflow_name = event["makoworkflow"]
        .as_str()
        .or_else(|| data["workflow_name"].as_str())
        .unwrap_or("")
        .to_owned();

    let malo_id = data["malo_id"]
        .as_str()
        .or_else(|| data["location_id"].as_str())
        .map(str::to_owned);

    let partner_mp_id = data["partner_mp_id"]
        .as_str()
        .or_else(|| data["sender"].as_str())
        .or_else(|| data["sender_mp_id"].as_str())
        .map(str::to_owned);

    let mdm_role = event["marktrole"].as_str().map(str::to_owned);
    // The class the event states (`makoakteur`) — never a principal, which
    // makod keeps in its event store.
    let akteur = event["makoakteur"]
        .as_str()
        .and_then(mako_engine::envelope::Eingriffsklasse::parse);

    let family = derive_family(
        &workflow_name,
        pid,
        event_sparte(data, partner_mp_id.as_deref()),
    );

    let erc_code = event["makoerc"]
        .as_str()
        .or_else(|| data["error_code"].as_str())
        .map(str::to_owned);
    // A withdrawal ends on the answer to the Stornierung, which is no answer to
    // the request: taken for one, it would date the answer to the withdrawal.
    let (antwort_code, antwort_codeliste) = if state_val == ProcessState::Cancelled {
        (None, None)
    } else {
        antwort_of(data)
    };

    // Look up existing projection to preserve started_at. A read failure is not
    // "no row": treating it as one re-anchors the deadline on this event.
    let existing = state.repo.get(process_id, &state.tenant).await?;
    let started_at = existing
        .as_ref()
        .map_or(event_time, |e| e.started_at.min(event_time));
    // The most human actor seen so far: a later system event never undoes a
    // person's touch. The upsert keeps the greater one too, against a
    // concurrent delivery.
    let eingriff = existing.as_ref().and_then(|e| e.eingriff).max(akteur);
    let was_terminal = existing.as_ref().is_some_and(|e| e.state.is_terminal());
    let existing_deadline = existing.as_ref().and_then(|e| e.deadline_at);
    let existing_source = existing.as_ref().and_then(|e| e.deadline_source.clone());

    // The Frist is anchored once and never moved. The fan-out is at-least-once,
    // so a redelivered `process.initiated` must not recompute it from its own
    // arrival: that would silently extend a regulatory window.
    // PID 21029 also identifies the LF/NB informational copy and the mME
    // notice. Only an explicitly addressed iMS wMSB event starts this clock.
    let blocking_order = matches!(
        workflow_name.as_str(),
        "gpke-sperrung-msb" | "geli-gas-sperrung-msb"
    );
    let supplied = data
        .get("market_reference")
        .cloned()
        .map(serde_json::from_value::<mako_service::market_reference::MarketReference>)
        .transpose()
        .map_err(|_| ObsError::ConflictingProjection(process_id))?;
    let stored = existing.as_ref().and_then(|p| p.market_reference.as_ref());
    if supplied
        .as_ref()
        .is_some_and(|r| !r.is_valid() || stored.is_some_and(|old| old != r))
    {
        return Err(ObsError::ConflictingProjection(process_id));
    }
    let modell_2 = matches!(
        (pid, workflow_name.as_str()),
        (55238, "emob-anmeldung") | (55240, "emob-zuordnungsende") | (55242, "emob-abmeldung")
    );
    let answer_context = if modell_2 {
        Some(modell_2_answer_context(
            pid,
            supplied.as_ref().or(stored),
            mdm_role.as_deref(),
            data,
        ))
    } else if blocking_order {
        use mako_service::market_reference::Direction;
        let sector = if workflow_name == "gpke-sperrung-msb" {
            "STROM"
        } else {
            "GAS"
        };
        match &supplied {
            Some(r)
                if pid == 17116
                    && r.direction == Direction::Inbound
                    && r.transaction.is_none()
                    && r.pruefidentifikator.as_deref() == Some("17116")
                    && r.sender.role == "NB"
                    && r.receiver.role == "MSB"
                    && data["partner_mp_id"] == r.sender.id
                    && data["own_mp_id"] == r.receiver.id
                    && mdm_role.as_deref() == Some("MSB")
                    && data.get("own_role").is_none_or(|role| role == "MSB")
                    && data["sparte"] == sector
                    && data["answer_context"] == "owed" =>
            {
                Some(AnswerContext::Owed)
            }
            Some(_) => return Err(ObsError::ConflictingProjection(process_id)),
            None => Some(AnswerContext::Unresolved),
        }
    } else if mako_wim::DEVICE_CHANGE_PIDS.contains(&pid)
        && ce_type == mako_events::mako::PROCESS_INITIATED
    {
        let answered_by = if crate::msb_module::NB_ANSWERED_PIDS.contains(&pid) {
            "NB"
        } else {
            "MSB"
        };
        if supplied.is_none() {
            Some(AnswerContext::Unresolved)
        } else if workflow_name == "wim-device-change"
            && mdm_role.as_deref() == Some(answered_by)
            && crate::msb_module::MsbWechselPayload::parse(event).is_some()
        {
            Some(AnswerContext::Owed)
        } else {
            return Err(ObsError::ConflictingProjection(process_id));
        }
    } else if pid == 17116 {
        Some(AnswerContext::Unresolved)
    } else {
        let context = ersteinbau_answer_context(pid, &workflow_name, mdm_role.as_deref(), data);
        match (context, supplied.as_ref()) {
            (Some(_), None) => Some(AnswerContext::Unresolved),
            (Some(context), Some(reference)) if !announcement_matches(reference, context, data) => {
                return Err(ObsError::ConflictingProjection(process_id));
            }
            _ => context,
        }
    };
    if modell_2 && supplied.is_some() && answer_context == Some(AnswerContext::Unresolved) {
        return Err(ObsError::ConflictingProjection(process_id));
    }
    let stored_context = existing.as_ref().map(|p| p.answer_context);
    if let (Some(stored), Some(incoming)) = (stored_context, answer_context)
        && stored != AnswerContext::Unresolved
        && incoming != AnswerContext::Unresolved
        && stored != incoming
    {
        return Err(ObsError::ConflictingProjection(process_id));
    }
    let frist = match (existing_deadline, answer_context, state_val) {
        (Some(_), _, _) => None,
        (None, None, _) if matches!(pid, 55238 | 55240 | 55242) => None,
        (None, _, _) if blocking_order && workflow_name == "geli-gas-sperrung-msb" => None,
        // Nr. 2 measures from receipt by the wMSB. The gMSB's outgoing
        // announcement establishes who must answer, but proves no receipt time.
        (None, Some(AnswerContext::Expected), ProcessState::Running)
            if ce_type == mako_events::mako::PROCESS_DELIVERED
                && pid == mako_fristen::antwort::ERSTEINBAU_VORABINFORMATION_PID =>
        {
            answer_frist(pid, event_time)
        }
        (None, Some(AnswerContext::Owed) | None, ProcessState::Initiated) => {
            answer_frist(pid, event_time)
        }
        (None, Some(_), _) => None,
        (None, None, _) => answer_frist(pid, started_at),
    };
    let (deadline_at, deadline_source) = match frist {
        Some(f) => (Some(f.due_at), Some(f.source.to_owned())),
        None => (existing_deadline, existing_source),
    };
    // No published Frist is `Unknown`, never `Green`: "we have not read that
    // Festlegung" and "there is time" must not render the same on a dashboard.
    let latest_event = existing
        .as_ref()
        .map_or(event_time, |p| p.last_event_at.max(event_time));
    let deadline_risk = DeadlineRisk::classify_opt(deadline_at, latest_event);

    // § 7a Abs. 5 EnWG Gleichbehandlung: detect affiliate initiators.
    //
    // Which PIDs count is read off the Antwortfrist table rather than hard-coded:
    // an initiating Lieferant is named in `new_supplier` on exactly the PIDs that
    // start a supply relationship, and those are the ones the Festlegung gives an
    // answer window. A literal list drifts from it — 55016 is a Kündigung whose
    // payload names no new supplier, and 55077 (erzeugende MaLo) is easy to omit.
    let initiator_is_affiliate = counterparty_is_affiliate(
        pid,
        data["new_supplier"].as_str(),
        partner_mp_id.as_deref(),
        &state.verbundene_lieferanten,
    );

    // A follow-up may describe the answering side. It cannot change who owed the original.
    let responsibility = stored_context
        .filter(|c| *c != AnswerContext::Unresolved)
        .or(answer_context)
        .unwrap_or_else(|| {
            use super::counterparty::{Schuldner, schuldner};
            match schuldner(pid, mdm_role.as_deref(), None) {
                Schuldner::Wir => AnswerContext::Owed,
                Schuldner::Gegenseite(_) => AnswerContext::Expected,
                Schuldner::OhneFrist | Schuldner::Unbestimmt => AnswerContext::Unresolved,
            }
        });
    let projection = ProcessProjection {
        market_reference: supplied.or_else(|| stored.cloned()),
        process_id,
        pid,
        family,
        workflow_name,
        state: state_val,
        malo_id,
        partner_mp_id,
        mdm_role,
        answer_context: responsibility,
        eingriff,
        deadline_at,
        deadline_source,
        deadline_risk,
        started_at,
        last_event_at: event_time,
        erc_code,
        answered_at: antwort_code.as_ref().map(|_| event_time),
        antwort_code,
        antwort_codeliste,
        initiator_is_affiliate,
        tenant: state.tenant.clone(),
    };

    // A swallowed failure would let marktd's fan-out mark the event delivered:
    // a lost `process.initiated` leaves no projection and no deadline, and the
    // process can then breach in silence. Fail loudly so the fan-out retries.
    state.repo.upsert(&projection).await?;
    info!(
        process_id = %process_id,
        pid,
        ce_type,
        state = ?state_val,
        "processd obs: upserted process projection"
    );

    if state_val.is_terminal() && !was_terminal {
        return Ok(Projected::Beendet { pid, eingriff });
    }
    Ok(Projected::Upserted)
}

fn modell_2_answer_context(
    pid: u32,
    reference: Option<&mako_service::market_reference::MarketReference>,
    own_role: Option<&str>,
    data: &serde_json::Value,
) -> AnswerContext {
    use mako_service::market_reference::Direction;
    let Some(reference) = reference else {
        return AnswerContext::Unresolved;
    };
    let (own, partner, context, label) = match reference.direction {
        Direction::Inbound => (
            &reference.receiver,
            &reference.sender,
            AnswerContext::Owed,
            "owed",
        ),
        Direction::Outbound => (
            &reference.sender,
            &reference.receiver,
            AnswerContext::Expected,
            "expected",
        ),
    };
    if data["own_mp_id"] == own.id
        && data["partner_mp_id"] == partner.id
        && own_role == Some(&own.role)
        && data["answer_context"] == label
        && reference.sender.role == "NB"
        && reference.receiver.role == if pid == 55240 { "LF" } else { "NB" }
        && reference.pruefidentifikator.as_deref() == Some(pid.to_string().as_str())
        && data["sparte"] == "STROM"
    {
        context
    } else {
        AnswerContext::Unresolved
    }
}

fn announcement_matches(
    reference: &mako_service::market_reference::MarketReference,
    context: AnswerContext,
    data: &serde_json::Value,
) -> bool {
    use mako_service::market_reference::Direction;
    let (direction, from, to) = match context {
        AnswerContext::Expected => (Direction::Outbound, "own_mp_id", "partner_mp_id"),
        AnswerContext::Owed | AnswerContext::Informational => {
            (Direction::Inbound, "partner_mp_id", "own_mp_id")
        }
        AnswerContext::Unresolved => return false,
    };
    reference.direction == direction
        && reference.pruefidentifikator.as_deref() == Some("21029")
        && reference.transaction.is_some()
        && reference.sender.role == "MSB"
        && data["empfaengerrolle"] == reference.receiver.role
        && data[from] == reference.sender.id
        && data[to] == reference.receiver.id
        && data
            .get("vorabinformation_ref")
            .is_none_or(|v| *v == reference.document)
        && data
            .get("vorgangsnummer")
            .is_none_or(|v| v.as_str() == reference.transaction.as_deref())
}

/// WiM Strom Teil 1 Kap. 3.5.2 Nr. 1–4, pp. 61–64 assigns these legs to
/// different parties even when a single deployment holds every Marktrolle.
fn ersteinbau_answer_context(
    pid: u32,
    workflow: &str,
    own_role: Option<&str>,
    data: &serde_json::Value,
) -> Option<AnswerContext> {
    if pid != mako_fristen::antwort::ERSTEINBAU_VORABINFORMATION_PID {
        return None;
    }
    if workflow != mako_wim::ersteinbau::WORKFLOW_NAME
        || data["sparte"] != "STROM"
        || data["own_role"].as_str() != own_role
    {
        return Some(AnswerContext::Unresolved);
    }
    Some(
        match (
            data["answer_context"].as_str(),
            own_role,
            data["empfaengerrolle"].as_str(),
        ) {
            (Some("owed"), Some("MSB"), Some("MSB")) => AnswerContext::Owed,
            (Some("expected"), Some("MSB"), Some("MSB")) => AnswerContext::Expected,
            (Some("informational"), Some("LF"), Some("LF"))
            | (Some("informational"), Some("NB"), Some("NB")) => AnswerContext::Informational,
            _ => AnswerContext::Unresolved,
        },
    )
}

/// The Antwortcode a counterparty's business answer carried, and the tree or
/// Codeliste it named: `data.antwortcode` and `data.codeliste`, the keys makod
/// writes on the `de.mako.engine.process.completed` of an answered Lieferbeginn
/// (55002/55003, 44002/44003 and the other `ANTWORT_PIDS_LF`).
///
/// A list without a code is no answer and yields neither: the pair is stored
/// as one, so a list can never be read beside another answer's code.
fn antwort_of(data: &serde_json::Value) -> (Option<String>, Option<String>) {
    let Some(code) = data["antwortcode"].as_str().filter(|c| !c.is_empty()) else {
        return (None, None);
    };
    let codeliste = data["codeliste"]
        .as_str()
        .filter(|l| !l.is_empty())
        .map(str::to_owned);
    (Some(code.to_owned()), codeliste)
}

/// Whether this process belongs in the § 7a Abs. 5 EnWG parity comparison, and
/// whether its counterparty is inside the operator's own undertaking.
///
/// **The comparison is over the processes the operator's *network* arm answers
/// for a Lieferant** — those are the ones where the network operator is the
/// party doing the treating, and the only ones a Gleichbehandlungsbericht can
/// say anything about. The set is read off the Antwortfrist table
/// (`answered_by == "NB"` in the GPKE and GeLi Gas families) rather than typed
/// out, so a Festlegung change moves both the deadline and the report.
///
/// A literal PID list gets this wrong in both directions: the Kündigung (55016)
/// is answered by the *old supplier* and belongs to no NB report, while 55077
/// (Anmeldung erzeugende Marktlokation) is an NB-answered Lieferbeginn that is
/// easy to omit.
///
/// The MP-ID compared is `new_supplier` where the message carries one and the
/// counterparty otherwise: an Abmeldung names no new supplier, but the Lieferant
/// being treated is still the sender.
fn counterparty_is_affiliate(
    pid: u32,
    new_supplier: Option<&str>,
    partner_mp_id: Option<&str>,
    verbundene_lieferanten: &HashSet<String>,
) -> bool {
    if verbundene_lieferanten.is_empty() || !is_nb_answered_lieferanten_process(pid) {
        return false;
    }
    new_supplier
        .or(partner_mp_id)
        .is_some_and(|mp| verbundene_lieferanten.contains(mp))
}

/// PIDs whose answer the operator's network arm owes a Lieferant.
///
/// Derived from the Antwortfrist table, so it cannot drift from the Festlegung.
pub(crate) fn is_nb_answered_lieferanten_process(pid: u32) -> bool {
    use mako_fristen::antwort::Family;
    mako_fristen::antwort::antwort_obligation(pid).is_some_and(|o| {
        o.answered_by == "NB" && matches!(o.family, Family::Gpke | Family::GeliGas)
    })
}

/// Every family `derive_family` can return, in the order the MCP schema
/// lists them.
///
/// The MCP `family` parameter is generated from this list, and
/// `every_derived_family_is_listed` sweeps the PID space and every workflow
/// prefix against it, so a family the projection writes cannot be missing
/// from the schema an agent filters by.
pub const FAMILIES: [&str; 10] = [
    "gpke",
    "wim",
    "geli-gas",
    "wim-gas",
    "gabi-gas",
    "mabis",
    "emob",
    "redispatch",
    "invoic-storno",
    "unknown",
];

/// The Sparte an event names, or the one its counterparty's MP-ID implies.
///
/// An explicit `data.sparte` (`STROM` / `GAS`) wins. Otherwise the coding
/// authority of the counterparty's MP-ID decides: a BDEW-Codenummer (NAD
/// DE3055 `293`) is a Strom market partner, a DVGW-Codenummer (`332`) a Gas
/// one (BDEW-AWH Identifikatoren V1.2 Kap. 2.2: „Für jede Sparte (Gas bzw. Strom)
/// und jede Rolle hat ein Marktteilnehmer genau eine MP-ID"). A GS1 GLN names
/// no Sparte, and neither does an absent or malformed MP-ID.
fn event_sparte(
    data: &serde_json::Value,
    counterparty_mp_id: Option<&str>,
) -> Option<mako_markt::domain::Sparte> {
    use mako_markt::domain::{MarktpartnerId, Sparte};
    match data["sparte"]
        .as_str()
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        Some("STROM") => return Some(Sparte::Strom),
        Some("GAS") => return Some(Sparte::Gas),
        _ => {}
    }
    let id = MarktpartnerId::new(counterparty_mp_id?).ok()?;
    match id.nad_agency_code() {
        "293" => Some(Sparte::Strom),
        "332" => Some(Sparte::Gas),
        _ => None,
    }
}

/// Derive the process family for a projection row.
///
/// Four sources, in order of authority:
///
/// 1. **The Antwortfrist table** — when a PID carries a published window, the
///    Festlegung that states it *is* the family. One fact, not a second guess.
/// 2. **The Sparte**, for a WiM PID that exists in both Sparten and carries no
///    window: the INSRPT Störungsmeldungen and the 31003 WiM-Rechnung.
/// 3. **The workflow name** `makod` put on the event, for PIDs with no window.
/// 4. **A PID range**, for events that carry neither.
///
/// The ranges are the weakest source and are kept only because billing, PARTIN
/// and INSRPT PIDs have no Antwortfrist and often no workflow name.
fn derive_family(
    workflow_name: &str,
    pid: u32,
    sparte: Option<mako_markt::domain::Sparte>,
) -> String {
    use mako_markt::domain::Sparte;
    if let Some(f) = antwortfrist_family(pid) {
        return f.to_owned();
    }
    // WiM runs one workflow for both Sparten — `wim-insrpt` carries the Strom
    // and the Gas Störungsmeldungen alike — so neither its name nor the PID
    // says which Sparte a process is in. Every INSRPT PID exists in both
    // (23005/23009: Strom MSB (Messlokation) → MSB (Marktlokation), WiM Strom
    // Teil 2; Gas MSB → NB, AWH WiM Gas 2.0 — PID-Übersicht 4.0, Lfd. Nr.
    // 31350/31400 Strom, 39730/39760 Gas), and so does the 31003 WiM-Rechnung
    // über Dienstleistungen im Messwesen (WiM Strom Teil 1 Kap. 3.7, AWH WiM
    // Gas 2.0 Kap. 4.7). The Sparte the event carries decides; without one the
    // workflow name and then the PID table answer `wim`.
    if is_wim_pid_of_both_sparten(pid) {
        match sparte {
            Some(Sparte::Gas) => return "wim-gas".to_owned(),
            Some(Sparte::Strom) => return "wim".to_owned(),
            None => {}
        }
    }
    if !workflow_name.is_empty() {
        // Longest prefix first: `wim-gas` must not be swallowed by `wim`.
        for prefix in [
            "gpke",
            "geli-gas",
            "wim-gas",
            "wim",
            "gabi-gas",
            "mabis",
            "emob",
            "redispatch",
        ] {
            if workflow_name.starts_with(prefix) {
                return prefix.to_owned();
            }
        }
    }
    match pid {
        // ── GPKE — Lieferwechsel Strom (BK6-24-174) ───────────────────────────
        55001..=55018 | 55022..=55024 | 55077 | 55080 | 55555 | 55607..=55609 => "gpke",
        17115..=17117 => "gpke",                 // ORDERS Sperrung Strom
        17134 | 17135 => "gpke",                 // ORDERS/ORDRSP Konfiguration Strom
        19001 | 19002 => "gpke", // ORDRSP Konfiguration / Geräteübernahme (multi-domain, gpke bucket)
        37000..=37006 => "gpke", // PARTIN Strom Kommunikationsdaten
        31001 | 31002 | 31005 | 31006 => "gpke", // INVOIC NNE/MMM/selbst ausgest. Strom
        // ── WiM — Messstellenbetrieb (BK6-24-174; AWH WiM Gas 2.0) ────────────
        55039..=55044 | 55051..=55053 | 55168..=55170 => "wim",
        17001..=17011 => "wim", // ORDERS Geräteübernahme (nMSB)
        // INSRPT and the WiM-Rechnung, beide Sparten — reached only when the
        // event names no Sparte; see `is_wim_pid_of_both_sparten`.
        23001 | 23003 | 23004 | 23005 | 23008 | 23009 | 23011 | 23012 => "wim",
        31003 => "wim",
        27001..=27003 => "wim",                 // PRICAT Preisliste
        31009 => "wim",                         // INVOIC MSB-Rechnung (Strom)
        35001..=35005 | 15001..=15005 => "wim", // REQOTE/QUOTES Preisanfrage
        // ── GeLi Gas — Lieferbeginn/-ende Gas (BK7-24-01-009) ─────────────────
        44001..=44024 => "geli-gas", // UTILMD G incl. 44022-44024 role-conditional
        37008..=37014 => "geli-gas", // PARTIN Gas Kommunikationsdaten
        31011 => "geli-gas",         // INVOIC AWH Sperrprozesse Gas (GNB→LFG)
        // ── WiM Gas — Messstellenbetrieb Gas (AWH WiM Gas 2.0) ───────────────
        44039..=44053 | 44168..=44170 | 44183 => "wim-gas",
        31004 => "invoic-storno", // INVOIC Stornorechnung — Sparte-neutral, cross-process (AHB Kap. 3.1.2)
        // ── GaBi Gas — Bilanzierung Gas (BK7-24-01-008) ──────────────────────────
        31007 | 31008 | 31010 => "gabi-gas", // INVOIC MMM-Rechnung / Kapazitätsrechnung
        13013 => "gabi-gas",                 // MSCONS Allokationsliste Gas (MMMA)
        17110 | 19110 => "gabi-gas",         // ORDERS/ORDRSP Allokationsliste Gas
        // ── MABIS — Bilanzkreisabrechnung Strom (BK6-24-174) ──────────────────
        13003 => "mabis",
        // ── NZR-EMob / Modell 2 (`mako-emob`) ────────────────────────────────
        55238..=55243 => "emob",
        // ── Redispatch 2.0 (`mako-redispatch`) — MSCONS 13021/13022 only;
        //    13020 and 13023 are MaBiS Summenzeitreihen ──────────────────────
        13021 | 13022 => "redispatch",
        _ => "unknown",
    }
    .into()
}

/// The family the Antwortfrist table names for `pid`, if it publishes a window.
fn antwortfrist_family(pid: u32) -> Option<&'static str> {
    mako_fristen::antwort::antwort_obligation(pid).map(|o| o.family.as_str())
}

/// WiM PIDs published in both Sparten that carry no Antwortfrist.
fn is_wim_pid_of_both_sparten(pid: u32) -> bool {
    matches!(
        pid,
        23_001 | 23_003 | 23_004 | 23_005 | 23_008 | 23_009 | 23_011 | 23_012 | 31_003
    )
}

/// The regulatory answer deadline for a process, and the citation behind it.
///
/// Single-sourced from [`mako_fristen::antwort`] — the same table `makod`
/// registers the deadline from and `processd` sizes its operator queue by, so
/// a projection breach alert and the process's own deadline are one number.
///
/// Returns `None` for a PID whose window no Festlegung this codebase has read
/// quantifies (billing, PARTIN, INSRPT, and the GeLi Gas processes whose Frist
/// is set per Netzbetreiber under Kap. 2.6). That is **unknown**, not
/// unbounded: the projection registers no deadline, so the process never appears in a
/// breach sweep on an instant nobody can cite.
///
/// No flat window is correct here: GPKE Teil 2 states clock times on the 1.
/// Werktag after the ÜT, and the GeLi Gas „10 Werktage" is the *supplier's*
/// Vorlauffrist rather than the Netzbetreiber's 4-Werktage answer window.
/// `the_projection_agrees_with_the_table_on_every_published_window` reads the PID list off
/// the table, so it cannot pass by only checking the families that agree.
pub fn answer_frist(
    pid: u32,
    started_at: time::OffsetDateTime,
) -> Option<mako_fristen::antwort::Antwortfrist> {
    mako_fristen::antwort::antwortfrist(pid, started_at)
}

/// The deadline instant alone.
#[must_use]
pub fn compute_deadline(
    pid: u32,
    started_at: time::OffsetDateTime,
) -> Option<time::OffsetDateTime> {
    answer_frist(pid, started_at).map(|f| f.due_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    // ── antwort_of ────────────────────────────────────────────────────────────

    /// The answer's code and its list travel together, and a list alone is
    /// no answer.
    #[test]
    fn the_answer_code_is_read_with_the_list_it_named() {
        let both = serde_json::json!({ "antwortcode": "A02", "codeliste": "E_0622" });
        assert_eq!(
            antwort_of(&both),
            (Some("A02".to_owned()), Some("E_0622".to_owned()))
        );
        let bare = serde_json::json!({ "antwortcode": "A02", "codeliste": null });
        assert_eq!(antwort_of(&bare), (Some("A02".to_owned()), None));
        let list_only = serde_json::json!({ "antwortcode": null, "codeliste": "E_0622" });
        assert_eq!(antwort_of(&list_only), (None, None));
        assert_eq!(
            antwort_of(&serde_json::json!({ "pid": 55_001 })),
            (None, None)
        );
    }

    // ── derive_family ─────────────────────────────────────────────────────────

    /// A PID with a published Frist takes its family from the Festlegung that
    /// states it — one fact, not a second guess beside the first.
    #[test]
    fn a_pid_with_a_published_frist_takes_its_family_from_the_table() {
        assert_eq!(derive_family("", 55_001, None), "gpke");
        assert_eq!(derive_family("", 44_001, None), "geli-gas");
        assert_eq!(derive_family("", 55_039, None), "wim");
        assert_eq!(derive_family("", 44_042, None), "wim-gas");
        // …even when the event's workflow name says otherwise.
        assert_eq!(derive_family("geli-gas-lieferbeginn", 55_001, None), "gpke");
    }

    #[test]
    fn the_workflow_name_decides_when_no_frist_is_published() {
        assert_eq!(derive_family("gpke-supplier-change", 31_001, None), "gpke");
        assert_eq!(derive_family("mabis-billing", 13_003, None), "mabis");
    }

    /// `wim-gas` must not be swallowed by the shorter `wim` prefix.
    #[test]
    fn the_longer_workflow_prefix_wins() {
        assert_eq!(derive_family("wim-gas-anmeldung", 23_005, None), "wim-gas");
        // 31003 exists in both Sparten and must not be bucketed as Gas.
        assert_eq!(derive_family("", 31_003, None), "wim");
        assert_eq!(derive_family("wim-insrpt", 23_001, None), "wim");
    }

    /// INSRPT 23005/23009 exist in both Sparten (PID-Übersicht 4.0, Lfd. Nr.
    /// 31350/31400 Strom, 39730/39760 Gas): the Sparte the event carries decides
    /// the family, never the PID alone.
    #[test]
    fn a_strom_insrpt_is_filed_under_wim_and_a_gas_one_under_wim_gas() {
        use mako_markt::domain::Sparte;
        for pid in [23_005, 23_009, 23_001, 31_003] {
            assert_eq!(derive_family("wim-insrpt", pid, Some(Sparte::Strom)), "wim");
            assert_eq!(
                derive_family("wim-insrpt", pid, Some(Sparte::Gas)),
                "wim-gas"
            );
            // Neither Sparte nor a Gas workflow name: the WiM family.
            assert_eq!(derive_family("", pid, None), "wim", "PID {pid}");
        }
    }

    /// The counterparty's coding authority names the Sparte: a BDEW-Codenummer
    /// (`99…`, NAD `293`) is Strom, a DVGW-Codenummer (`98…`, NAD `332`) Gas.
    #[test]
    fn the_counterparty_mp_id_names_the_sparte() {
        use mako_markt::domain::Sparte;
        let none = serde_json::json!({});
        assert_eq!(
            event_sparte(&none, Some("9900357000004")),
            Some(Sparte::Strom)
        );
        assert_eq!(
            event_sparte(&none, Some("9800000000003")),
            Some(Sparte::Gas)
        );
        assert_eq!(event_sparte(&none, Some("4000000000000")), None);
        assert_eq!(event_sparte(&none, None), None);
        // An explicit Sparte outranks the MP-ID.
        let gas = serde_json::json!({ "sparte": "GAS" });
        assert_eq!(event_sparte(&gas, Some("9900357000004")), Some(Sparte::Gas));
    }

    #[test]
    fn emob_and_redispatch_have_their_own_family() {
        assert_eq!(derive_family("emob-anmeldung", 0, None), "emob");
        assert_eq!(
            derive_family("redispatch-aktivierung", 0, None),
            "redispatch"
        );
        assert_eq!(derive_family("", 13_021, None), "redispatch");
        assert_eq!(derive_family("", 13_022, None), "redispatch");
        // 13020/13023 are MaBiS Summenzeitreihen, not Redispatch.
        assert_ne!(derive_family("", 13_020, None), "redispatch");
        assert_ne!(derive_family("", 13_023, None), "redispatch");
        for pid in mako_emob_modellwechsel_pids() {
            assert_eq!(derive_family("", pid, None), "emob", "PID {pid}");
        }
    }

    /// The Modellwechsel PIDs `mako-emob` registers (BK6-20-160 Anlage 6).
    fn mako_emob_modellwechsel_pids() -> [u32; 6] {
        [55_238, 55_239, 55_240, 55_241, 55_242, 55_243]
    }

    /// Every family the projection can write is in [`FAMILIES`], which the MCP
    /// schema is generated from.
    #[test]
    fn every_derived_family_is_listed() {
        use mako_markt::domain::Sparte;
        let workflows = [
            "",
            "gpke-x",
            "geli-gas-x",
            "wim-gas-x",
            "wim-x",
            "gabi-gas-x",
            "mabis-x",
            "emob-x",
            "redispatch-x",
            "other",
        ];
        for pid in 0..=99_999_u32 {
            for wf in workflows {
                for sparte in [None, Some(Sparte::Strom), Some(Sparte::Gas)] {
                    let f = derive_family(wf, pid, sparte);
                    assert!(
                        FAMILIES.contains(&f.as_str()),
                        "derive_family({wf:?}, {pid}, {sparte:?}) = {f:?} is not in FAMILIES"
                    );
                }
            }
        }
    }

    #[test]
    fn the_pid_range_is_the_last_resort() {
        assert_eq!(derive_family("", 31_009, None), "wim"); // MSB-Rechnung
        assert_eq!(derive_family("", 37_008, None), "geli-gas"); // PARTIN Gas
        assert_eq!(derive_family("", 31_011, None), "geli-gas"); // AWH Sperrprozesse Gas
        assert_eq!(derive_family("", 13_013, None), "gabi-gas"); // MSCONS MMMA
        assert_eq!(derive_family("", 31_004, None), "invoic-storno");
        assert_eq!(derive_family("", 99_999, None), "unknown");
        assert_eq!(derive_family("", 0, None), "unknown");
    }

    // ── The Antwortfrist ──────────────────────────────────────────────────────

    /// A GPKE Anmeldung is due at a clock time on the next Werktag.
    ///
    /// BK6-24-174 Teil 2 states 11:00 Uhr des 1. WT nach dem ÜT, so a Friday
    /// arrival is answerable until Monday and a Tuesday-evening one has under
    /// sixteen hours. A flat 24 h breaches the first on Saturday and calls the
    /// second healthy nine hours late.
    #[test]
    fn a_gpke_anmeldung_is_not_twenty_four_hours() {
        let started = datetime!(2026-07-17 14:00 UTC); // Friday
        let f = answer_frist(55_001, started).expect("published");
        assert_ne!(f.due_at, started + time::Duration::hours(24));
        assert_eq!(f.due_at.date(), time::macros::date!(2026 - 07 - 20));
        assert!(f.source.contains("BK6-24-174"));
    }

    /// A Gas Anmeldung is four Werktage, not the supplier's ten.
    #[test]
    fn a_gas_anmeldung_is_four_werktage() {
        let started = datetime!(2026-03-02 09:00 UTC); // Monday
        let f = answer_frist(44_001, started).expect("published");
        assert_eq!(f.due_at.date(), time::macros::date!(2026 - 03 - 06));
    }

    /// WiM Strom keeps four distinct windows.
    #[test]
    fn wim_strom_is_per_pid() {
        let started = datetime!(2026-07-14 08:00 UTC);
        let all: std::collections::BTreeSet<_> = [55_039_u32, 55_042, 55_051, 55_168]
            .into_iter()
            .map(|p| compute_deadline(p, started).expect("published"))
            .collect();
        assert_eq!(all.len(), 4);
    }

    /// The projection and the engine resolve the same instant, for every published PID,
    /// on every day of a year.
    ///
    /// Reading the PID list off the table is what makes this exhaustive: a
    /// hand-written list checks only the families that already agree.
    #[test]
    fn the_projection_agrees_with_the_table_on_every_published_window() {
        let mut day = datetime!(2026-01-01 09:00 UTC);
        for _ in 0..365 {
            for o in mako_fristen::antwort::all() {
                assert_eq!(
                    compute_deadline(o.trigger_pid, day),
                    mako_fristen::antwort::antwort_deadline(o.trigger_pid, day),
                    "PID {} at {day}",
                    o.trigger_pid
                );
            }
            day += time::Duration::days(1);
        }
    }

    /// The ESA Wertebestellung is monitored like any other WiM process: its
    /// four inbound PIDs carry published windows, so a Werteanfrage or
    /// Bestellung that goes unanswered is visible as a breach rather than as a
    /// process with no deadline at all.
    #[test]
    fn the_esa_wertebestellung_is_monitored() {
        let received = datetime!(2026-03-02 08:00 UTC); // Monday
        for pid in [35_003_u32, 17_007, 17_008, 39_002] {
            let f = answer_frist(pid, received)
                .unwrap_or_else(|| panic!("PID {pid} must carry a published window"));
            assert!(f.due_at > received, "PID {pid}");
            assert!(
                f.source.contains("Teil 2"),
                "PID {pid} draws its window from WiM Teil 2, got {:?}",
                f.source
            );
            assert_eq!(derive_family("", pid, None), "wim", "PID {pid}");
        }
    }

    /// The §7a Abs. 5 Gleichbehandlung report covers the processes the
    /// operator's **network** arm answers for a Lieferant. An ESA order is
    /// answered by the MSB and names no Lieferant, so it must stay out.
    #[test]
    fn an_esa_order_is_not_in_the_affiliate_report() {
        let own: HashSet<String> = ["9900357000004".to_owned()].into_iter().collect();
        for pid in [35_003_u32, 17_007, 17_008, 39_002] {
            assert!(
                !counterparty_is_affiliate(pid, None, Some("9900357000004"), &own),
                "PID {pid} is an MSB obligation, not an NB one"
            );
        }
    }

    /// A PID with no published window gets no deadline — unknown, not
    /// unbounded, and never measured against an instant nobody can cite.
    #[test]
    fn an_unpublished_window_yields_no_deadline() {
        let t = datetime!(2026-07-14 00:00 UTC);
        // 44020 Änderungsmeldung zur Bestandsliste is the GeLi Gas process
        // whose Frist really is per-Netzbetreiber. 44010 is not: AWH GeLi Gas
        // Kap. 2.5.2 Nr. 4 quantifies it at Ablauf des 3. WT, so leaving it
        // without a deadline would raise no breach alert for the supplier's own
        // answer window.
        for pid in [31_001_u32, 37_000, 23_001, 44_020, 13_003] {
            assert!(compute_deadline(pid, t).is_none(), "PID {pid}");
        }
        for pid in [44_007_u32, 44_010] {
            assert!(
                compute_deadline(pid, t).is_some(),
                "PID {pid} has a published Antwortfrist"
            );
        }
    }

    /// No deadline is not the same as plenty of time.
    #[test]
    fn no_deadline_classifies_as_unknown_risk() {
        let now = datetime!(2026-07-14 00:00 UTC);
        assert_eq!(DeadlineRisk::classify_opt(None, now), DeadlineRisk::Unknown);
    }

    // ── § 7a Abs. 5 EnWG parity scope ─────────────────────────────────────────

    fn own(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    /// The parity set is the NB-answered Lieferanten processes, taken from the
    /// Antwortfrist table.
    #[test]
    fn the_parity_set_is_the_nb_answered_lieferanten_processes() {
        for pid in [55_001_u32, 55_077, 55_004, 44_001, 44_004] {
            assert!(
                is_nb_answered_lieferanten_process(pid),
                "PID {pid} is answered by the NB for a Lieferant"
            );
        }
    }

    /// **55016 is the Kündigung, answered by the old supplier — never the NB.**
    ///
    /// It was in the literal list the report used, so an NB's own parity figures
    /// counted a process the NB does not handle. Its payload also names no
    /// `new_supplier`, so the flag could never be set on it: a bucket that
    /// silently contributed only denominators.
    #[test]
    fn the_kuendigung_is_not_in_the_nb_parity_set() {
        assert!(!is_nb_answered_lieferanten_process(55_016));
        assert!(!is_nb_answered_lieferanten_process(44_016));
        // 55007 is NB-*initiated* and answered by the LF — also out of scope.
        assert!(!is_nb_answered_lieferanten_process(55_007));
        // 44013 is answered by the Ersatz-/Grundversorger, not the NB.
        assert!(!is_nb_answered_lieferanten_process(44_013));
        // WiM is an MSB process, not a Lieferanten one.
        assert!(!is_nb_answered_lieferanten_process(55_039));
    }

    #[test]
    fn an_affiliate_initiator_is_flagged_and_a_third_party_is_not() {
        let ours = own(&["9900357000004", "9800357000004"]);
        assert!(counterparty_is_affiliate(
            55_001,
            Some("9900357000004"),
            None,
            &ours
        ));
        assert!(!counterparty_is_affiliate(
            55_001,
            Some("9912345678901"),
            None,
            &ours
        ));
    }

    /// An Abmeldung names no new supplier; the Lieferant being treated is still
    /// the sender, so the counterparty MP-ID carries the comparison.
    #[test]
    fn a_message_without_a_new_supplier_falls_back_to_the_counterparty() {
        let ours = own(&["9900357000004"]);
        assert!(counterparty_is_affiliate(
            55_004,
            None,
            Some("9900357000004"),
            &ours
        ));
    }

    /// A deployment that configured no MP-IDs flags nothing, rather than
    /// flagging everything or nothing-by-accident.
    #[test]
    fn an_unconfigured_deployment_flags_nothing() {
        assert!(!counterparty_is_affiliate(
            55_001,
            Some("9900357000004"),
            None,
            &HashSet::new()
        ));
    }
}
