//! ERP command ingestion API — `POST /api/v1/commands`.
//!
//! The ERP names the MaKo command it wants triggered; the engine resolves the
//! Marktrolle, dispatches to the workflow and renders the EDIFACT. BO4E objects
//! are master data and are never used for routing, so each command takes a
//! typed [`ErpCommand`] envelope that embeds BO4E objects beside the process
//! fields BO4E does not carry.
//!
//! **Marktrolle.** A single-role command (`gpke.lieferbeginn.anmelden` → `LF`)
//! infers it from the name; a multi-role command
//! (`wim.geraetewechsel.beauftragen` → `NB` or `MSB`) requires `marktrolle`. A
//! role outside `--marktrollen` is refused with `422 role_not_configured`.
//!
//! **`Idempotency-Key`** is required. The accepted response is stored under it
//! for 24 h and replayed verbatim on a retry; reusing one key for a different
//! command or payload is refused with `422 idempotency_key_reuse`.
//!
//! ```json
//! {
//!   "command": "gpke.lieferende.anmelden",
//!   "payload": { "malo_id": "10001234558", "lieferende_datum": "2026-12-31",
//!                "transaktionsgrund": "ZT5" }
//! }
//! ```
//!
//! ## What the ERP supplies vs. what the engine derives
//!
//! The ERP supplies only what the engine cannot know: which location the
//! process concerns, the process dates and process-specific hints. The engine
//! owns the rest:
//!
//! | Field | Source |
//! |---|---|
//! | sender MP-ID | the operator's own party (`--tenant-id`) |
//! | receiver MP-ID, MSB MP-ID, MeLo IDs | the MaLo cache, keyed by `marktlokationsId` |
//! | Prüfidentifikator | the command name |
//! | message reference, document date | the EDIFACT renderer at dispatch |
//!
//! The ERP seeds the MaLo cache via `PUT /admin/malo/{malo_id}` from the NB's
//! `MaloIdentResultPositive`; until it does, the command is refused with
//! `422 malo_not_found`. WiM Gerätewechsel is keyed by `melo_id` instead.
//!
//! The command set, its roles and primary PIDs live in
//! `registry::COMMAND_REGISTRY` — the single source this module dispatches
//! from.
//!
//! ## Invoicing commands (`gpke.abrechnung.*`)
//!
//! These answer an inbound INVOIC by its `invoice_ref`, with flat scalar
//! fields (`remadv_ref`, and on an Abweisung `ablehnungsgrund`, `antwort_code` /
//! `antwort_codeliste`), not a BO4E `Rechnung`. An outgoing document with
//! positions is built and gated by `billingd`, `invoicd` or `netzbilanzd`.

use mako_engine::envelope::Akteur;
use mako_engine::process::RunOptions;
use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::IntoResponse,
};
use mako_engine::{
    deadline::Deadline,
    ids::{ProcessId, TenantId},
    marktrolle::{DeploymentRoles, LicensingError, Marktrolle, resolve_role},
    metrics::EngineMetrics,
    registry::ProcessRegistry as _,
    types::{BikoId, BillingPeriod, MaLo, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator},
    version::WorkflowId,
    workflow::OccupiesBusinessKey as _,
};
use mako_gabi_gas::{
    GaBiGasInvoicWorkflow, GaBiGasMehrMindermengenWorkflow, GaBiGasNominationWorkflow, GasDay,
    INVOIC_WORKFLOW_NAME as GABI_GAS_INVOIC_WORKFLOW_NAME, MehrMindermengenCommand,
    NOMINATION_WORKFLOW_NAME as GABI_GAS_NOMINATION_WORKFLOW_NAME, NominationCommand,
    NomresAcceptance,
};
use mako_geli_gas::{
    GELI_GAS_DATENABRUF_WORKFLOW_NAME, GELI_GAS_SPERRPROZESSE_INVOIC_WORKFLOW_NAME,
    GasSupplierChangeCommand, GeliGasDatenabrufCommand, GeliGasDatenabrufWorkflow,
    GeliGasLfAnmeldungCommand, GeliGasLfAnmeldungWorkflow, GeliGasSperrprozesseInvoicWorkflow,
    GeliGasSupplierChangeWorkflow, LF_ANMELDUNG_ANFRAGE_PIDS,
};
use mako_gpke::{
    AnkuendigungZuordnungLfCommand, GpkeAbrechnungWorkflow, GpkeAnkuendigungZuordnungLfWorkflow,
    GpkeLfAbmeldungWorkflow, GpkeLfAnmeldungWorkflow, GpkeSupplierChangeWorkflow,
    LfAnmeldungCommand, SupplierChangeCommand,
};
use mako_invoic::InvoicCommand;
use mako_mabis::{BillingCommand, MabisBillingWorkflow};
use mako_markt::repository::{
    NetzzugangAktion, NetzzugangAntrag, NetzzugangAntragTyp, NetzzugangStatus,
};
use mako_wim::invoic::WimInvoicWorkflow;
use mako_wim::steuerungsauftrag::{SteuerungsauftragCommand, WimSteuerungsauftragWorkflow};
use mako_wim::{DeviceChangeCommand, WimDeviceChangeWorkflow};
use mako_wim::{PreisanfrageCommand, WimPreisanfrageWorkflow};
use rubo4e::identifiers::{MaloId, MeloId};
use serde::{Deserialize, Serialize};
use tracing::info;
use utoipa::ToSchema;

use crate::cedar_authz::{CedarAuthorizer, CommandResource};
use crate::malo_cache::{MaloIdentResultCache, SlateDbMaloCache};

// ── Identifier extraction helpers ─────────────────────────────────────────────

/// Extract and validate a `malo_id` field from an ERP JSON payload.
///
/// Returns a 422-ready [`DispatchError::InvalidPayload`] when:
/// - the `malo_id` key is absent or not a JSON string, or
/// - the string fails BDEW MaLo-ID validation (11 digits + alternating-weight
///   checksum, per BDEW MaLo-ID spec).
///
/// Returns the validated identifier as a domain-typed
/// [`mako_engine::types::MaLo`] (constructed from the rubo4e-validated value)
/// so the type survives past the boundary; string sinks use `.as_str()`.
fn extract_malo_id(payload: &serde_json::Value) -> Result<MaLo, DispatchError> {
    let s = payload
        .get("malo_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"malo_id\" (11-digit Marktlokations-ID)".into(),
            )
        })?;
    s.parse::<MaloId>()
        .map(|id| MaLo::new(id.as_ref()))
        .map_err(|e| DispatchError::InvalidPayload(format!("invalid malo_id {s:?}: {e}")))
}

/// Require a non-empty string field from an ERP JSON payload.
///
/// The 422 names the field, because a command refused for a missing key is
/// otherwise indistinguishable from one refused for a wrong value.
fn require_payload_str(
    payload: &serde_json::Value,
    field: &'static str,
) -> Result<String, DispatchError> {
    payload
        .get(field)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("payload must contain a non-empty {field:?}"))
        })
}

/// `SG12 NAD+VY` — the beteiligte Marktpartner a Zuordnungs-Meldung names.
///
/// A list because UTILMD AHB Strom Bedingung `[518]` says „Es sind **alle**
/// Altlieferanten anzugeben, an die eine Abmeldeanfrage gesendet wird": a
/// Geschäftsvorfall-3 Marktlokation is split across Tranchen and so across
/// several LFA. A bare string is accepted as a one-element list, which is the
/// shape every other case takes.
fn beteiligte_marktpartner(payload: &serde_json::Value) -> Vec<MarktpartnerCode> {
    match payload.get("beteiligte_marktpartner") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(MarktpartnerCode::new)
            .collect(),
        Some(serde_json::Value::String(one)) if !one.is_empty() => {
            vec![MarktpartnerCode::new(one.clone())]
        }
        _ => Vec::new(),
    }
}

fn displacement_origin(payload: &serde_json::Value) -> Result<(MaLo, ProcessId), DispatchError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Origin {
        malo_id: MaloId,
        anmeldung_process_id: ProcessId,
    }
    let body: Origin = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    Ok((MaLo::new(body.malo_id.as_ref()), body.anmeldung_process_id))
}

#[must_use = "inspect the dated supply record"]
async fn supply_record(
    state: &CommandsApiState,
    parent: &str,
    nb: &str,
) -> Result<mako_markt::repository::VersorgungsStatusRecord, DispatchError> {
    let source = state.marktd_client.as_ref().ok_or_else(|| {
        DispatchError::MarktdUnavailable(
            "marktd is required for the dated supplier assignments".into(),
        )
    })?;
    source
        .get_versorgung(parent)
        .await
        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
        .filter(|r| r.malo_id.as_ref() == parent && r.nb_mp_id == nb)
        .ok_or_else(|| DispatchError::StammdatenUnvollstaendig {
            malo_id: parent.into(),
            fehlend: vec![
                "the originating supply record and its confirmed future assignments".into(),
            ],
        })
}

#[must_use = "retain the displaced assignments with the confirmation"]
async fn collect_displacements(
    state: &CommandsApiState,
    sector: mako_engine::types::Sparte,
    record: &mako_markt::repository::VersorgungsStatusRecord,
    nb: &str,
    tranche: Option<&str>,
    start: time::Date,
    exclusive_end: Option<time::Date>,
) -> Result<Vec<mako_engine::lf_vorgang::DisplacedSupplier>, DispatchError> {
    let parent = record.malo_id.as_ref();
    if record.nb_mp_id != nb {
        return Err(DispatchError::InvalidPayload(
            "the supply record belongs to a different Netzbetreiber".into(),
        ));
    }
    let mut displaced = Vec::new();
    for z in record.displaced_after(start, exclusive_end, tranche) {
        let missing = || DispatchError::StammdatenUnvollstaendig {
            malo_id: parent.into(),
            fehlend: vec![
                "the confirmed LFZ, start and named Tranche of each displaced share".into(),
            ],
        };
        let location = z.tranche_id.as_deref().unwrap_or(parent);
        if rubo4e::identifiers::MarktpartnerId::new(&z.lf_mp_id).is_err()
            || location.parse::<MaloId>().is_err()
            || !(rust_decimal::Decimal::ZERO < z.prozent
                && z.prozent <= rust_decimal::Decimal::ONE_HUNDRED)
            || (z.prozent < rust_decimal::Decimal::ONE_HUNDRED) != z.tranche_id.is_some()
            || z.tranche_id.as_deref() == Some(parent)
        {
            return Err(missing());
        }
        let original_application = match z.process_id {
            Some(id) => match sector {
                mako_engine::types::Sparte::Strom => {
                    gpke::confirmed_assignment_origin(state, id.into(), parent, nb, z).await?
                }
                mako_engine::types::Sparte::Gas => {
                    geli_gas::confirmed_assignment_origin(state, id.into(), parent, nb, z).await?
                }
            },
            None => None,
        };
        displaced.push(mako_engine::lf_vorgang::DisplacedSupplier {
            original_application,
            supplier: mako_engine::types::MarktpartnerCode::new(z.lf_mp_id.clone()),
            location: mako_engine::types::MaLo::new(location),
            tranche: z.tranche_id.is_some(),
            start: z.zuordnungsbeginn.ok_or_else(missing)?.to_string(),
        });
    }
    Ok(displaced)
}

fn anmeldung_meldepflicht_key(anmeldung: &str) -> Result<String, DispatchError> {
    let id = uuid::Uuid::parse_str(anmeldung)
        .map_err(|_| DispatchError::InvalidPayload("invalid anmeldung_process_id".into()))?;
    Ok(lieferbeginn_inquiry_key(id.into()))
}

struct InquiryOrigin<'a> {
    process_id: &'a str,
    location: &'a str,
    new_supplier: &'a str,
    transaction: &'a str,
    requested_start: time::Date,
    received_at: time::OffsetDateTime,
}

/// An inquiry must repeat the terms and receipt of its addressed application.
async fn inquiry_origin(
    state: &CommandsApiState,
    claim: InquiryOrigin<'_>,
    gas: bool,
) -> Result<u32, DispatchError> {
    use mako_engine::event_store::EventStore as _;
    let parent = uuid::Uuid::parse_str(claim.process_id)
        .map(ProcessId::from_uuid)
        .map_err(|_| DispatchError::InvalidPayload("invalid anmeldung_process_id".into()))?;
    let events = state
        .store
        .load(&mako_engine::ids::StreamId::for_process(
            state.tenant_id,
            &parent,
        ))
        .await?;
    let mismatch = || {
        DispatchError::InvalidPayload("inquiry requires its originating application, parties, location, transaction and original receipt time".into())
    };
    let first = events.first().ok_or_else(mismatch)?;
    let (pid, malo, sender, receiver, reference, start) = if gas {
        let mako_geli_gas::GasSupplierChangeEvent::Initiated {
            pruefidentifikator,
            malo_id,
            sender,
            receiver,
            vorgang,
            process_date,
            ..
        } = first.decode().map_err(|_| mismatch())?
        else {
            return Err(mismatch());
        };
        if pruefidentifikator.as_u32() != 44_001 {
            return Err(mismatch());
        }
        (
            pruefidentifikator,
            malo_id,
            sender,
            receiver,
            vorgang.vorgangsnummer.unwrap_or_default(),
            process_date,
        )
    } else {
        let mako_gpke::SupplierChangeEvent::Initiated {
            pruefidentifikator,
            location_id,
            new_supplier,
            grid_operator,
            transaktionsgrund_ergaenzung,
            vorgangsnummer,
            process_date,
            ..
        } = first.decode().map_err(|_| mismatch())?
        else {
            return Err(mismatch());
        };
        if !matches!(pruefidentifikator.as_u32(), 55_001 | 55_077) {
            return Err(mismatch());
        }
        if pruefidentifikator.as_u32() == 55_077
            && transaktionsgrund_ergaenzung.as_deref() == Some("ZW2")
        {
            return Err(DispatchError::JointTrancheInformationUnresolved);
        }
        (
            pruefidentifikator,
            location_id,
            new_supplier,
            grid_operator,
            vorgangsnummer,
            process_date,
        )
    };
    if first.received_at != Some(claim.received_at)
        || malo.as_str() != claim.location
        || reference.is_empty()
        || reference != claim.transaction
        || sender.as_str() != claim.new_supplier
        || eog_stammdaten::stichtag(&start)? != claim.requested_start
        || state.own_mp_id(&[if gas { "GNB" } else { "NB" }], "")? != receiver.as_str()
    {
        return Err(mismatch());
    }
    Ok(pid.as_u32())
}

pub(crate) const JOINT_TRANCHE_INFORMATION: &str = "Review the original Anmeldung and its dated Tranche shares. GPKE Teil 2, chapter 2.1.2 step 2 requires one joint Information. UTILMD AHB Strom 2.2, chapter 8.11 provides no field for the individual shares.";

pub(crate) fn lieferbeginn_inquiry_key(parent: ProcessId) -> String {
    format!("meldepflicht:{parent}")
}

/// Spawn a one-message Meldepflicht process and register it under its MaLo.
///
/// No duplicate guard under the MaLo and no deadline. A Meldepflicht has no Antwortnachricht,
/// so nothing resumes the process and nothing can be late on it; and three of
/// them are owed on the same Marktlokation around one Lieferbeginn, so refusing
/// the second as a duplicate would drop an obligation the Festlegung states.
/// A repeated request finds its own process by its Idempotency-Key
/// ([`idempotency::in_request`]).
async fn spawn_meldung_process<W>(
    state: &CommandsApiState,
    workflow_name: &'static str,
    malo_id: &MaLo,
    command: W::Command,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    Arc<mako_engine::store_slatedb::SlateDbStore>: mako_engine::event_store::AtomicAppend,
{
    let process_id = spawn_process::<W>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(workflow_name, latest_format_version()),
        command,
        &[],
        &[malo_id.as_str()],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// Extract and validate a `melo_id` field from an ERP JSON payload.
///
/// Returns a 422-ready [`DispatchError::InvalidPayload`] when:
/// - the `melo_id` key is absent or not a JSON string, or
/// - the string fails BDEW MeLo-ID validation (ISO 3166-1 alpha-2 prefix
///   + 31 digits, per BO4E / WiM spec).
fn extract_melo_id(payload: &serde_json::Value) -> Result<MeLo, DispatchError> {
    let s = payload
        .get("melo_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"melo_id\" (Messlokations-ID, e.g. DE000…)".into(),
            )
        })?;
    s.parse::<MeloId>()
        .map(|id| MeLo::new(id.as_ref()))
        .map_err(|e| DispatchError::InvalidPayload(format!("invalid melo_id {s:?}: {e}")))
}

/// Extract a `invoice_ref` field from an ERP JSON payload.
///
/// Used for billing commands (`gpke.abrechnung.annehmen`/`ablehnen`) where the
/// business key is the INVOIC message-reference rather than a MaLo-ID.
/// Returns a 422-ready [`DispatchError::InvalidPayload`] when the field is absent.
fn extract_invoice_ref(payload: &serde_json::Value) -> Result<String, DispatchError> {
    payload
        .get("invoice_ref")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"invoice_ref\" (EDIFACT INVOIC message reference)".into(),
            )
        })
}

/// The Belegnummer of the outbound REMADV a settle/dispute command emits.
///
/// It must equal the wire UNH reference the renderer puts out, because the
/// invoice issuer correlates its process by it. Callers may supply one
/// (`remadv_ref`) when they are re-driving an answer; otherwise a fresh one is
/// minted, which is the ordinary case — the answer is sent once.
fn remadv_message_ref(payload: &serde_json::Value) -> mako_engine::types::MessageRef {
    let raw = payload
        .get("remadv_ref")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                crate::edifact_renderer::msg_ref_from_uuid(&format!(
                    "REMADV{}",
                    uuid::Uuid::new_v4()
                ))
            },
            str::to_owned,
        );
    mako_engine::types::MessageRef::new(raw)
}

/// Read the published Antwortcode(s) a Nicht-Zahlungsavis must carry.
///
/// `SG7 AJT` is **Muss** on every REMADV Abweisung — DE 4465 the code, DE 1082
/// the Entscheidungsbaum that publishes it — so a refusal without one gives the
/// issuer nothing to correct. `invoicd` resolves both from
/// [`mako_pruefung::codes::rechnungspruefung`] and puts them here.
///
/// `None` when the caller supplied neither. The workflow then falls back to the
/// plain Abweisung 33002 and the renderer refuses to emit an `AJT` it does not
/// have, which surfaces as an incomplete answer rather than a wrong one.
fn remadv_antwort(payload: &serde_json::Value) -> Option<mako_invoic::RemadvAntwort> {
    let ebd = payload
        .get("antwort_codeliste")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?;
    // The itemised form, when `invoicd` walked a tree that answers with a set.
    let befunde: Vec<mako_invoic::RemadvBefund> = payload
        .get("antwort_befunde")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| {
            payload
                .get("antwort_code")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|code| {
                    vec![mako_invoic::RemadvBefund {
                        code: code.to_owned(),
                        ebene: "summe".to_owned(),
                        positionsnummer: None,
                        detail: None,
                    }]
                })
                .unwrap_or_default()
        });
    if befunde.is_empty() {
        return None;
    }
    let remadv_pid = payload
        .get("remadv_pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(mako_invoic::ABWEISUNG_PID);
    Some(mako_invoic::RemadvAntwort {
        ebd: ebd.to_owned(),
        befunde,
        remadv_pid,
    })
}

// ── Submodules ────────────────────────────────────────────────────────────────
//
// `types`, `handler`, and `registry` hold the command-API machinery; the
// remaining submodules hold one market-communication domain each. Everything
// is re-exported here so the flat `crate::commands_api::*` paths keep working.

mod berechnungsformel;
mod e_rechnung;
mod eog_stammdaten;
mod ersteinbau;
mod esa;
mod gabi_gas;
mod gda_stammdaten;
mod geli_gas;
mod geli_geschaeftsdatenanfrage;
pub(crate) mod generation_assignment;
mod geschaeftsdatenanfrage;
mod gpke;
mod handler;
pub mod idempotency;
mod invoic_stellen;
mod lf_anmeldung_gas;
mod lieferbeginn_receipts;
mod supplier_execution;
mod supplier_order;
pub(crate) use lieferbeginn_receipts::has_signed_confirmation;
mod billing_offer;
mod emob;
mod lokationsbuendel_aenderung;
mod mabis;
mod msb_antworten;
mod netzbilanz;
mod netzzugang;
pub mod probe;
mod redispatch_eiv;
mod registry;
mod sperrung_nb;
mod stornierung;
mod types;
mod vorgangsnummer;
mod wim;

#[cfg(test)]
mod akteur_tests;
#[cfg(test)]
mod command_coverage_tests;
#[cfg(test)]
mod geli_frist_tests;
#[cfg(test)]
mod geli_lf_anmeldung_tests;
#[cfg(test)]
mod geli_stammdaten_aenderung_tests;
#[cfg(test)]
mod gpke_lf_anmeldung_tests;
#[cfg(test)]
mod invoic_stellen_tests;
/// Deliberately corrupt only the index so replay must reject the wrong location.
#[cfg(test)]
async fn seed_stale_alias(state: &CommandsApiState, key: &str, alias: &str, expected: usize) {
    let registry = state.store.as_process_registry();
    let ids = registry
        .lookup_correlated(state.tenant_id, key)
        .await
        .unwrap();
    assert_eq!(ids.len(), expected);
    for id in ids {
        registry
            .register_correlated(state.tenant_id, alias, id.process_id, id)
            .await
            .unwrap();
    }
    assert_eq!(
        registry
            .lookup_correlated(state.tenant_id, alias)
            .await
            .unwrap()
            .len(),
        expected
    );
}

#[cfg(test)]
mod msb_antworten_tests;
#[cfg(test)]
mod neuanlage_tests;
#[cfg(test)]
mod outbound_answer_tests;
#[cfg(test)]
mod payload_tests;
#[cfg(test)]
mod spawn_tests;
#[cfg(test)]
#[path = "../../../tests/it/stammdaten_fixture.rs"]
mod stammdaten_fixture;

pub use handler::*;
pub use registry::*;
pub use types::*;

use berechnungsformel::*;
use ersteinbau::*;
use esa::*;
use gabi_gas::*;
use geli_gas::*;
use geli_geschaeftsdatenanfrage::*;
use geschaeftsdatenanfrage::*;
use gpke::*;
use lokationsbuendel_aenderung::*;
use mabis::*;
use msb_antworten::*;
use netzbilanz::*;
use netzzugang::*;
use redispatch_eiv::*;
use sperrung_nb::*;
use stornierung::*;
use supplier_order::*;
use wim::*;

/// Return the current BDEW format-version `WorkflowId` for `gpke-lf-anmeldung`.
///
/// Uses the most recent format version from the compiled `edi-energy` profile
/// registry — the same strategy as the AS4 ingest layer.
fn current_workflow_id() -> WorkflowId {
    // Prefer the latest compiled FV.  Falls back to a known good FV if
    // the registry is somehow empty (should never happen in production).
    WorkflowId::new(
        mako_gpke::lf_anmeldung::WORKFLOW_NAME,
        latest_format_version(),
    )
}

/// The latest BDEW format version **in force today**, for stamping an outbound
/// process.
///
/// Not simply the registry's newest: a profile is compiled in as soon as BDEW
/// publishes it, six months before its Anwendungszeitpunkt (Allgemeine
/// Festlegungen 6.1d Kap. 2.5). EDIFACT has no Übergangsfrist, so a message
/// stamped with the next release before its Stichtag is refused by the
/// counterparty — the registry is filtered to `valid_from <= heute()` first.
pub(crate) fn latest_format_version() -> mako_engine::version::FormatVersion {
    format_version_on(mako_fristen::heute())
}

fn format_version_on(date: time::Date) -> mako_engine::version::FormatVersion {
    edi_energy::registry::ReleaseRegistry::global()
        .format_versions_in_force_on(date)
        .into_iter()
        .filter_map(|s| mako_engine::version::FormatVersion::parse(&s).ok())
        .max()
        .unwrap_or_else(|| {
            mako_engine::version::FormatVersion::parse("FV2025-10-01")
                .expect("fallback FV is valid")
        })
}

// ── Spawn ─────────────────────────────────────────────────────────────────────

/// Spawn a fresh `W` process and write everything the spawn consists of in one
/// atomic batch: its events, its outbox entries, its `deadlines` and its
/// correlation `keys`.
///
/// The keys are not an index to be written afterwards. The duplicate guard
/// ([`find_occupying_process`]) and every follow-up command find a process
/// only through them, so a spawn whose events and outbound message are durable
/// while its key is not is invisible: the follow-up answers `process_not_found`
/// and the ERP's re-issue of the same command spawns a second process and sends
/// a second message the counterparty cannot be made to forget. One batch makes
/// the spawn either findable or absent. The ingest spawn writes the same batch
/// (`Process::run` with `RunOptions::correlations`), and
/// `cargo xtask check-atomic-spawn` refuses a door that registers a key in a
/// separate write after it spawns.
///
/// `deadlines` are `(label, due_at)` pairs; each label must be one the
/// workflow's deadline arm matches.
///
/// # Errors
///
/// Propagates the workflow's rejection of `command` and any store failure,
/// including a key the correlation index refuses. Nothing is written then.
pub(crate) async fn spawn_process<W>(
    store: &Arc<mako_engine::store_slatedb::SlateDbStore>,
    tenant_id: TenantId,
    workflow_id: WorkflowId,
    command: W::Command,
    deadlines: &[(&'static str, time::OffsetDateTime)],
    keys: &[&str],
) -> Result<ProcessId, mako_engine::error::EngineError>
where
    W: mako_engine::workflow::Workflow,
    Arc<mako_engine::store_slatedb::SlateDbStore>: mako_engine::event_store::AtomicAppend,
{
    // A rehearsal writes nothing. Its doors stop at their pre-send check; a
    // door that reached this point inside one is refused before the write.
    if probe::active() {
        return Err(mako_engine::error::EngineError::store(
            "a rehearsal reached spawn_process — a rehearsal writes nothing",
        ));
    }
    let mut process = mako_engine::process::Process::<
        W,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::new(Arc::clone(store), tenant_id, workflow_id.clone());
    if let Some(process_id) = idempotency::next_process_id() {
        process = process.with_process_id(process_id);
        // The request already spawned this process and died before its answer
        // was recorded: the retry gets the process, not a second message.
        if mako_engine::event_store::EventStore::stream_version(&**store, process.stream_id())
            .await?
            > 0
        {
            return Ok(process_id);
        }
    }
    let process = process.with_rolle(
        ROLLE
            .try_with(|role| crate::party_registry::ahb_rolle(role).map(Into::into))
            .ok()
            .flatten(),
    );
    let process_id = process.process_id();
    let identity = process.identity();
    let deadlines: Vec<Deadline> = deadlines
        .iter()
        .map(|&(label, due_at)| {
            Deadline::new(
                process.stream_id().clone(),
                process_id,
                tenant_id,
                workflow_id.clone(),
                label,
                due_at,
            )
        })
        .collect();
    #[cfg_attr(
        not(test),
        expect(unused_mut, reason = "only the test fault point appends")
    )]
    let mut correlations: Vec<mako_engine::event_store::CorrelationEntry> = keys
        .iter()
        .map(|&key| mako_engine::event_store::CorrelationEntry {
            tenant_id,
            tag: key.to_owned(),
            process_id,
            identity: identity.clone(),
        })
        .collect();
    #[cfg(test)]
    if key_registration_fault() {
        // A tag the correlation index refuses, so the store itself rejects the
        // key write.
        correlations.push(mako_engine::event_store::CorrelationEntry {
            tenant_id,
            tag: "fault\0key".to_owned(),
            process_id,
            identity,
        });
    }
    process
        .run(
            command,
            befehls_optionen()?
                .deadlines(&deadlines)
                .correlations(&correlations),
        )
        .await?;
    Ok(process_id)
}

tokio::task_local! {
    /// Who the command running on this task is attributed to — scoped by
    /// [`dispatch_command`] (or [`als`]) and read where a process is run.
    static AKTEUR: Akteur;
}

/// Run `fut` on behalf of `akteur`: every process it runs stamps its events
/// with that actor.
pub(crate) async fn als<F: std::future::Future>(akteur: Akteur, fut: F) -> F::Output {
    AKTEUR.scope(akteur, fut).await
}

/// The actor of the command running on this task — for a door that enqueues
/// a message without running a process.
fn befehls_akteur() -> Result<Akteur, DispatchError> {
    AKTEUR.try_with(Clone::clone).map_err(|_| {
        DispatchError::Engine(mako_engine::error::EngineError::store(
            "a command reached its door with no actor — nothing is written",
        ))
    })
}

/// The options a command door runs a process with: the actor its caller
/// stated. A door reached outside [`als`] has no actor and writes nothing —
/// a missing actor is a refusal, never [`Akteur::System`] by default.
fn befehls_optionen() -> Result<RunOptions<'static>, mako_engine::error::EngineError> {
    AKTEUR.try_with(|a| RunOptions::by(a.clone())).map_err(|_| {
        mako_engine::error::EngineError::store(
            "a command reached a process with no actor — nothing is written",
        )
    })
}

tokio::task_local! {
    /// The Marktrolle the command running on this task acts in, as
    /// [`validate_command`] resolved it — recorded on every process it spawns.
    static ROLLE: Box<str>;
}

/// Run `fut` acting as `marktrolle` (`LF`, `LFG`, `GNB`, …): a process it spawns
/// records the role in its AHB spelling (`LF`, `NB`, `MSB`, …), which is what
/// a Cedar policy decides a process read on.
pub(crate) async fn in_rolle<F: std::future::Future>(marktrolle: &str, fut: F) -> F::Output {
    ROLLE.scope(marktrolle.into(), fut).await
}

#[cfg(test)]
tokio::task_local! {
    /// Test-only fault point: while set, the spawn's business-key write is
    /// refused by the store.
    pub(crate) static KEY_REGISTRATION_FAULT: bool;
}

/// Whether [`KEY_REGISTRATION_FAULT`] is set for the current task.
#[cfg(test)]
pub(crate) fn key_registration_fault() -> bool {
    KEY_REGISTRATION_FAULT.try_with(|f| *f).unwrap_or(false)
}

// ── Duplicate guard ───────────────────────────────────────────────────────────

/// What [`find_occupying_process`] found, and the business-key lock it took.
///
/// The caller holds this until its spawn has committed: the lock is what makes
/// the occupancy check and the spawn one step, and dropping it early reopens the
/// window two concurrent spawns pass through together.
struct KeyOccupancy {
    /// The process still holding the key, if any.
    process: Option<ProcessId>,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

/// Replay all holders under the spawn lock. Only a single live holder
/// identifies a duplicate. Finished streams may still have index entries.
async fn find_occupying_process<W>(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &str,
) -> Result<KeyOccupancy, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::State: mako_engine::workflow::OccupiesBusinessKey,
{
    // Held by the caller across this check and its spawn: the ingest
    // dispatcher spawns on the same index under the same lock, so a concurrent
    // command, or an inbound message for the same key, waits rather than
    // passing the check beside this one and spawning a second process.
    let guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(business_key)
        .await;
    let existing = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, business_key)
        .await
        .map_err(DispatchError::Engine)?;

    let mut active = Vec::new();
    for identity in existing
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == workflow_name)
    {
        let process_id = identity.process_id;
        let candidate = mako_engine::process::Process::<
            W,
            Arc<mako_engine::store_slatedb::SlateDbStore>,
        >::from_identity(Arc::clone(&state.store), identity);
        if candidate
            .state()
            .await
            .map_err(DispatchError::Engine)?
            .occupies_business_key()
        {
            active.push(process_id);
            continue;
        }
        // Retire finished entries so the replacement's answer finds one live stream.
        if let Err(e) = state
            .store
            .as_process_registry()
            .remove_correlated(state.tenant_id, business_key, process_id)
            .await
        {
            tracing::warn!(
                business_key,
                workflow_name,
                %process_id,
                error = %e,
                "duplicate guard: could not retire the finished process's correlation entry",
            );
        } else {
            tracing::debug!(
                business_key,
                workflow_name,
                %process_id,
                "duplicate guard: prior process has finished — entry retired, not blocking",
            );
        }
    }
    let process = match active.as_slice() {
        [] => None,
        [id] => Some(*id),
        _ => {
            return Err(DispatchError::AmbiguousProcess {
                business_key: business_key.to_owned(),
                candidates: active,
            });
        }
    };
    Ok(KeyOccupancy {
        process,
        _guard: guard,
    })
}

// ── Phase 3 — Response command dispatchers ────────────────────────────────────
//
// These dispatchers look up an active process by MaLo / MeLo business key
// using the `ProcessRegistry` correlated index and route the ERP response
// command into the appropriate workflow.

/// Look up the single active process for `business_key` under `workflow_name`
/// and execute `make_command` against it.
///
/// Returns `ProcessNotFound` when no active process exists and `AmbiguousProcess`
/// when more than one active process is found (data integrity violation).
async fn dispatch_to_process<W, F>(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
    make_command: F,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: Default + serde::Serialize,
    F: FnOnce() -> W::Command,
{
    dispatch_to_process_keyed::<W, F>(state, business_key, workflow_name, &[], make_command).await
}

/// [`dispatch_to_process`] that additionally indexes the resumed process under
/// `extra_keys`.
///
/// The ESA registers its process under the Belegnummer of each outbound
/// REQOTE/ORDERS/ORDCHG it sends, so the MSB's answer — which carries no LOC —
/// can be correlated back by the reference that PID's own Zuordnungsschlüssel
/// names (`AAV`, `ON` or `ACW`; see [`mako_wim::esa::korrelation`]).
async fn dispatch_to_process_keyed<W, F>(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
    extra_keys: &[&str],
    make_command: F,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: Default + serde::Serialize,
    F: FnOnce() -> W::Command,
{
    let identity = find_identity(state, business_key, workflow_name).await?;
    dispatch_to_identity::<W, F>(state, identity, extra_keys, make_command).await
}

/// Check what an answer body states beside its Antwortcode.
///
/// Every answer door takes one body — the code, the tree it was resolved in,
/// its DE 1131 and the Cluster — so a caller never needs to know which door
/// fixes the tree. A stated `antwort_tree` or `antwort_codeliste` must name the
/// tree the door resolved the code in, and a stated `zustimmung` must agree
/// with the code's Cluster: either disagreement means the caller meant an
/// answer this door is not about to send.
fn antwort_rahmen(
    payload: &serde_json::Value,
    tree: &str,
    zustimmung: bool,
) -> Result<(), DispatchError> {
    for key in ["antwort_tree", "antwort_codeliste"] {
        if let Some(stated) = payload.get(key)
            && stated.as_str() != Some(tree)
        {
            return Err(DispatchError::InvalidPayload(format!(
                "\"{key}\" {stated} does not name {tree}, the tree this command answers in"
            )));
        }
    }
    if let Some(stated) = payload.get("zustimmung")
        && stated.as_bool() != Some(zustimmung)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "\"zustimmung\" {stated} contradicts the Antwortcode, which {tree} publishes as {}",
            if zustimmung {
                "a Zustimmung"
            } else {
                "an Ablehnung"
            }
        )));
    }
    Ok(())
}

async fn decision_identity(
    state: &CommandsApiState,
    key: &str,
    workflow_name: &'static str,
    payload: &serde_json::Value,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    let id = payload
        .get("process_id")
        .map(|v| {
            serde_json::from_value(v.clone())
                .map_err(|_| DispatchError::InvalidPayload("invalid process_id".into()))
        })
        .transpose()?;
    find_correlated_identity(state, key, workflow_name, id).await
}

async fn dispatch_to_identity<W, F>(
    state: &CommandsApiState,
    identity: mako_engine::ids::ProcessIdentity,
    extra_keys: &[&str],
    make_command: F,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: Default + serde::Serialize,
    F: FnOnce() -> W::Command,
{
    let process_id = identity.process_id;
    // The Belegnummern land in the same write as the command's events: an
    // answer that references only this Belegnummer has no other way back to
    // the process, so the key must be durable exactly when the message is.
    let keys = correlation_entries(state, &identity, extra_keys);
    let format_version = identity.workflow_id.format_version.clone();
    let process = mako_engine::process::Process::<
        W,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity);

    let domain_cmd = make_command();
    if probe::active() {
        let current = process.state().await?;
        return rehearse_resume::<W>(&current, &format_version, domain_cmd);
    }
    process
        .run(
            domain_cmd,
            befehls_optionen()?
                .correlations(&keys)
                .snapshot(&state.snapshot_store, state.snapshot_interval),
        )
        .await?;

    Ok(DispatchOutcome::Dispatched { process_id })
}

/// Build the command against the process state and its original format version.
async fn dispatch_to_process_in_version<W, F>(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
    make_command: F,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: Default + serde::Serialize,
    F: FnOnce(&W::State, &mako_engine::version::FormatVersion) -> Result<W::Command, DispatchError>,
{
    let identity = find_identity(state, business_key, workflow_name).await?;
    dispatch_to_identity_in_version::<W, F>(state, identity, &[], make_command).await
}

fn answering_strom_msb(state: &CommandsApiState) -> Result<&str, DispatchError> {
    // The envelope role identifies the exact party when a deployment operates several Strom MSBs.
    ROLLE
        .try_with(|role| state.parties.mp_id_for_role(role))
        .unwrap_or_else(|_| state.parties.mp_id_for_role("MSB"))
        .filter(|id| {
            state.parties.sparte_of(id) == Some(crate::party_registry::RoleSparte::Strom)
                && state.parties.ahb_rolle(id) == Some("MSB")
        })
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "the answering role must identify the addressed Strom MSB".into(),
            )
        })
}

// A null selector must never broaden a command to the last remaining order.
fn present_selector<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn select_market_reference(
    mut candidates: Vec<(
        mako_engine::ids::ProcessIdentity,
        mako_service::market_reference::MarketReference,
    )>,
    requested: Option<&mako_service::market_reference::MarketReference>,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    let mut matches = candidates
        .iter()
        .enumerate()
        .filter(|(_, (_, r))| requested.is_none_or(|expected| expected == r));
    let selected = matches.next().map(|(index, _)| index);
    let ambiguous = matches.next().is_some();
    if !ambiguous && let Some(index) = selected {
        return Ok(candidates.swap_remove(index).0);
    }
    Err(DispatchError::MarketReferenceMismatch {
        ambiguous,
        candidates: candidates.into_iter().map(|(_, r)| r).collect(),
    })
}

/// `extra_keys` as in [`dispatch_to_identity`].
async fn dispatch_to_identity_in_version<W, F>(
    state: &CommandsApiState,
    identity: mako_engine::ids::ProcessIdentity,
    extra_keys: &[&str],
    make_command: F,
) -> Result<DispatchOutcome, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::Command: mako_engine::workflow::CommandPayload + Clone,
    W::State: Default + serde::Serialize,
    F: FnOnce(&W::State, &mako_engine::version::FormatVersion) -> Result<W::Command, DispatchError>,
{
    let process_id = identity.process_id;
    let keys = correlation_entries(state, &identity, extra_keys);
    let format_version = identity.workflow_id.format_version.clone();
    let process = mako_engine::process::Process::<
        W,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity);

    let current = process.state().await?;
    let domain_cmd = make_command(&current, &format_version)?;
    if probe::active() {
        return rehearse_resume::<W>(&current, &format_version, domain_cmd);
    }
    process
        .run(
            domain_cmd,
            befehls_optionen()?
                .correlations(&keys)
                .snapshot(&state.snapshot_store, state.snapshot_interval),
        )
        .await?;

    Ok(DispatchOutcome::Dispatched { process_id })
}

/// The non-empty `keys` as entries written with a command's events.
fn correlation_entries(
    state: &CommandsApiState,
    identity: &mako_engine::ids::ProcessIdentity,
    keys: &[&str],
) -> Vec<mako_engine::event_store::CorrelationEntry> {
    keys.iter()
        .filter(|k| !k.is_empty())
        .map(|k| mako_engine::event_store::CorrelationEntry {
            tenant_id: state.tenant_id,
            tag: (*k).to_owned(),
            process_id: identity.process_id,
            identity: identity.clone(),
        })
        .collect()
}

/// Inside a rehearsal a resumed process is not run: the workflow's pure
/// `handle` on its current state yields the outbox the run would write, the
/// rehearsal takes it, and the door ends here — so every answer door that
/// resumes a process is stopped before its write, whether or not it runs its
/// own pre-send check first. A command the workflow refuses is the door's
/// refusal, as on the real run.
fn rehearse_resume<W: mako_engine::workflow::Workflow>(
    current: &W::State,
    format_version: &mako_engine::version::FormatVersion,
    command: W::Command,
) -> Result<DispatchOutcome, DispatchError> {
    let out = W::handle(current, command)
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::from(e)))?;
    probe::halt(format_version, &out.outbox);
    Err(DispatchError::Geprobt)
}

/// The one running process of `workflow_name` under `business_key`.
async fn find_identity(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    find_correlated_identity(state, business_key, workflow_name, None).await
}

async fn find_correlated_identity(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
    process_id: Option<mako_engine::ids::ProcessId>,
) -> Result<mako_engine::ids::ProcessIdentity, DispatchError> {
    correlated_owner(state, business_key, Some(workflow_name), process_id)
        .await?
        .ok_or_else(|| DispatchError::ProcessNotFound {
            business_key: business_key.to_owned(),
            workflow_name,
        })
}

/// A duplicate receipt identifies the same owner regardless of registry iteration order.
async fn correlated_owner(
    state: &CommandsApiState,
    business_key: &str,
    workflow: Option<&str>,
    process: Option<mako_engine::ids::ProcessId>,
) -> Result<Option<mako_engine::ids::ProcessIdentity>, DispatchError> {
    let mut owners = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, business_key)
        .await?;
    owners.retain(|id| {
        workflow.is_none_or(|name| id.workflow_id.name.as_ref() == name)
            && process.is_none_or(|expected| id.process_id == expected)
    });
    match owners.as_slice() {
        [] => Ok(None),
        [owner] => Ok(Some(owner.clone())),
        _ => Err(DispatchError::AmbiguousProcess {
            business_key: business_key.to_owned(),
            candidates: owners.iter().map(|id| id.process_id).collect(),
        }),
    }
}

/// The current state of the one running process of `workflow_name` under
/// `business_key` — for a door that must read a fact the process holds (its
/// Stichtag) before it can assemble the command.
async fn current_state<W>(
    state: &CommandsApiState,
    business_key: &str,
    workflow_name: &'static str,
) -> Result<W::State, DispatchError>
where
    W: mako_engine::workflow::Workflow,
    W::State: Default + serde::Serialize,
{
    let identity = find_identity(state, business_key, workflow_name).await?;
    Ok(mako_engine::process::Process::<
        W,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity)
    .state()
    .await?)
}

fn reviewed_message(
    wire: &str,
    message_type: edi_energy::MessageType,
    track: edi_energy::ReleaseTrack,
) -> Result<(edi_energy::AnyMessage, edi_energy::Pruefidentifikator), DispatchError> {
    use edi_energy::EdiEnergyMessage as _;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let segments = edifact::from_bytes(wire.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let profile = edi_energy::ReleaseRegistry::global()
        .profile_for_date_and_track(message_type, mako_fristen::heute(), track)
        .ok_or_else(|| invalid("no active EDIFACT profile"))?;
    if segments
        .first()
        .is_none_or(|s| s.tag != "UNH" || s.component_str(1, 4) != Some(profile.release().as_str()))
        || segments.last().is_none_or(|s| s.tag != "UNT")
        || segments
            .iter()
            .filter(|s| matches!(s.tag.as_ref(), "UNB" | "UNH" | "UNT" | "UNZ"))
            .count()
            != 2
    {
        return Err(invalid("expected one current message from UNH to UNT"));
    }
    let msg = edi_energy::parse(wire.as_bytes())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    if profile
        .validate(&segments, Some(pid))
        .iter()
        .any(edi_energy::profile::validate::bars_sending)
    {
        return Err(invalid("the message fails its published profile"));
    }
    Ok((msg, pid))
}

pub(super) fn cmd_gas_readings_request<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_readings(s, p, true))
}

pub(super) fn cmd_electricity_readings_request<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_readings(s, p, false))
}

async fn issue_readings(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    gas: bool,
) -> Result<DispatchOutcome, DispatchError> {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::types::ReadingOrder;
    use mako_engine::workflow::Workflow as _;
    use mako_geli_gas::mscons::{GasMsconsDatenCommand, GeliGasMsconsWorkflow};
    use mako_gpke::datenabruf::{DatenabrufCommand, GpkeDatenabrufWorkflow};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
    }
    let body: Request = mako_service::json_from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.into());
    let (msg, pid) = reviewed_message(
        &body.message,
        edi_energy::MessageType::Orders,
        edi_energy::ReleaseTrack::Short,
    )?;
    let (requester, operator) = crate::adapters::message_parties(&msg)
        .ok_or_else(|| invalid("expected one sender and one recipient"))?;
    let (own, peer) = if gas { ("LFG", "NB") } else { ("LF", "MSB") };
    if pid.as_u32() != 17102
        || state.parties.mp_id_for_role(own) != Some(requester)
        || requester == operator
        || state
            .parties
            .ahb_rolle(operator)
            .is_some_and(|role| role != peer)
        || (gas && operator.starts_with("99"))
        || (!gas && operator.starts_with("98"))
    {
        return Err(invalid(
            "expected a 17102 from the configured LF to the responsible operator in the same sector",
        ));
    }
    let one = |tag: &str, qualifier: Option<&str>| {
        let mut segments = msg
            .segments()
            .iter()
            .filter(|s| s.tag == tag && qualifier.is_none_or(|q| s.component_str(0, 0) == Some(q)));
        let first = segments.next()?;
        segments.next().is_none().then_some(first)
    };
    let number = crate::adapters::document_number(&msg)
        .ok_or_else(|| invalid("expected one BGM order number"))?;
    let point = one("LOC", Some("172"))
        .and_then(|s| s.component_str(1, 0))
        .ok_or_else(|| invalid("expected one LOC+172 delivery point"))?;
    let melo = MeloId::new(point).is_ok();
    let malo = MaloId::new(point).is_ok();
    let bgm = one("BGM", None).and_then(|s| s.component_str(0, 0));
    let imd = one("IMD", None).and_then(|s| s.component_str(1, 0));
    let reply_pid = match (gas, bgm, imd) {
        (true, Some("7"), Some("Z11")) if melo || malo => 13008,
        (true, Some("7"), Some("Z12")) if melo => 13002,
        (true, Some("7"), Some("Z35")) if malo => 13009,
        (false, Some("7"), Some("Z11")) if melo => 13018,
        (false, Some("7"), Some("Z12")) if melo => 13017,
        (false, Some("7"), Some("Z35")) if malo => 13019,
        (false, Some("Z28"), None) if malo => 13016,
        (false, Some("Z48"), None) if malo => 13025,
        _ => {
            return Err(invalid(
                "BGM, IMD and LOC+172 must name a supported reading product in the selected sector",
            ));
        }
    };
    let instant = |q| {
        one("DTM", Some(q))
            .filter(|s| s.component_str(0, 2) == Some("303"))
            .and_then(|s| crate::adapters::parse_dtm_datetime(s.component_str(0, 1)?, Some("303")))
            .ok_or_else(|| invalid("expected one dated SG29 reading period"))
    };
    let from = instant("163")?;
    let until = instant("164")?;
    if from >= until {
        return Err(invalid("the reading period must end after it starts"));
    }
    let order = ReadingOrder {
        document: number.into(),
        requester: requester.into(),
        operator: operator.into(),
        point: point.into(),
        reply_pid,
        from,
        until,
    };
    let key = mako_service::market_reference::document_key(17102, requester, operator, number);
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    if let Some(known) = correlated_owner(state, &key, None, None).await? {
        return Err(DispatchError::DuplicateProcess {
            process_id: known.process_id,
            malo_id: key,
        });
    }
    let fv = latest_format_version();
    let process_id = if gas {
        let cmd = GasMsconsDatenCommand::Issue {
            order,
            message: body.message,
        };
        let out = GeliGasMsconsWorkflow::handle(&Default::default(), cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
        eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &out.outbox)?;
        spawn_process::<GeliGasMsconsWorkflow>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(mako_geli_gas::mscons::WORKFLOW_NAME, fv),
            cmd,
            &[],
            &[&key],
        )
        .await?
    } else {
        let cmd = DatenabrufCommand::IssueReadings {
            complaint: None,
            order,
            message: body.message,
            sent_at: time::OffsetDateTime::now_utc(),
        };
        let out = GpkeDatenabrufWorkflow::handle(&Default::default(), cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
        eog_stammdaten::refuse_what_the_gate_refuses(state, &fv, &out.outbox)?;
        spawn_process::<GpkeDatenabrufWorkflow>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(mako_gpke::datenabruf::WORKFLOW_NAME, fv),
            cmd,
            &[],
            &[&key],
        )
        .await?
    };
    Ok(DispatchOutcome::Spawned { process_id })
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(r: &[&str]) -> Vec<String> {
        r.iter().map(|s| s.to_string()).collect()
    }

    // ── Single-role commands ──────────────────────────────────────────────────

    #[test]
    fn single_role_inferred_without_marktrolle() {
        let role = validate_command("gpke.lieferbeginn.anmelden", None, &roles(&["LF"])).unwrap();
        assert_eq!(role, "LF");
    }

    #[test]
    fn single_role_asserted_marktrolle_is_ignored() {
        // For single-role commands the asserted marktrolle is always ignored.
        // An ERP connector that always sends marktrolle should not be rejected.
        let role =
            validate_command("gpke.lieferbeginn.anmelden", Some("NB"), &roles(&["LF"])).unwrap();
        assert_eq!(role, "LF"); // canonical role, not what ERP asserted
    }

    #[test]
    fn nb_role_resolved_for_bestaetigen() {
        let role =
            validate_command("gpke.lieferbeginn.bestaetigen", None, &roles(&["NB"])).unwrap();
        assert_eq!(role, "NB");
    }

    #[test]
    fn gnb_role_resolved_for_gas_bestaetigen() {
        let role =
            validate_command("geli.lieferbeginn.bestaetigen", None, &roles(&["GNB"])).unwrap();
        assert_eq!(role, "GNB");
    }

    #[test]
    fn lfg_role_resolved_for_gas_lieferbeginn() {
        let role = validate_command("geli.lieferbeginn.anmelden", None, &roles(&["LFG"])).unwrap();
        assert_eq!(role, "LFG");
    }

    // ── Instance configuration enforcement ───────────────────────────────────

    #[test]
    fn lf_instance_may_issue_lf_commands() {
        let lf = roles(&["LF"]);
        assert!(validate_command("gpke.lieferbeginn.anmelden", None, &lf).is_ok());
        assert!(validate_command("gpke.lieferende.anmelden", None, &lf).is_ok());
        assert!(validate_command("gpke.kuendigung.anmelden", None, &lf).is_ok());
    }

    #[test]
    fn nb_instance_may_not_issue_lf_command() {
        // Resolves to LF; NB is not configured → RoleNotConfigured.
        let nb = roles(&["NB"]);
        assert!(validate_command("gpke.lieferbeginn.anmelden", None, &nb).is_err());
    }

    #[test]
    fn lf_instance_may_not_issue_nb_command() {
        // Resolves to NB; LF is not configured for NB role.
        let lf = roles(&["LF"]);
        assert!(validate_command("gpke.lieferbeginn.bestaetigen", None, &lf).is_err());
    }

    #[test]
    fn dual_fuel_instance_permits_strom_and_gas() {
        let lf_lfg = roles(&["LF", "LFG"]);
        assert!(validate_command("gpke.lieferbeginn.anmelden", None, &lf_lfg).is_ok());
        assert!(validate_command("geli.lieferbeginn.anmelden", None, &lf_lfg).is_ok());
    }

    #[test]
    fn strom_only_instance_blocks_gas_commands() {
        let lf = roles(&["LF"]);
        assert!(validate_command("geli.lieferbeginn.anmelden", None, &lf).is_err());
    }

    #[test]
    fn gas_only_instance_blocks_strom_commands() {
        let lfg = roles(&["LFG"]);
        assert!(validate_command("gpke.lieferbeginn.anmelden", None, &lfg).is_err());
    }

    // ── Multi-role commands ───────────────────────────────────────────────────

    #[test]
    fn multi_role_requires_marktrolle() {
        // wim.geraetewechsel.beauftragen → NB or MSB; no marktrolle → err.
        assert!(validate_command("wim.geraetewechsel.beauftragen", None, &roles(&["NB"])).is_err());
    }

    #[test]
    fn nb_may_initiate_geraetewechsel() {
        assert!(
            validate_command(
                "wim.geraetewechsel.beauftragen",
                Some("NB"),
                &roles(&["NB"])
            )
            .is_ok()
        );
    }

    #[test]
    fn msb_may_initiate_geraetewechsel() {
        assert!(
            validate_command(
                "wim.geraetewechsel.beauftragen",
                Some("MSB"),
                &roles(&["MSB"])
            )
            .is_ok()
        );
    }

    #[test]
    fn lf_may_not_initiate_geraetewechsel() {
        // LF is not in the permitted set → RoleNotPermitted.
        assert!(
            validate_command(
                "wim.geraetewechsel.beauftragen",
                Some("LF"),
                &roles(&["LF"])
            )
            .is_err()
        );
    }

    /// The Sparte-neutral Storno must be answerable by everyone it can reach.
    ///
    /// PID 31004 cancels an invoice from *any* billing family (INVOIC AHB
    /// Kap. 3.1.2 — GPKE, MMM, WiM Strom + Gas, Kapazität, AWH, GeLi), so whoever
    /// could receive the original can receive its cancellation. Its permitted
    /// set is the union of the families' own sets, derived here rather than
    /// trusted: a role missing from the hand-written list cannot answer a
    /// cancellation of an invoice it received itself, and a role beyond it
    /// answers a cancellation of an invoice it never received.
    #[test]
    fn the_storno_answers_every_family_it_cancels() {
        let family_commands = [
            "gpke.abrechnung.annehmen",
            "wim.rechnung.annehmen",
            "gabi.rechnung.annehmen",
            "invoic.sonstige-leistung.annehmen",
        ];
        let mut required: Vec<Marktrolle> = Vec::new();
        for command in family_commands {
            let d = COMMAND_REGISTRY
                .iter()
                .find(|d| d.name == command)
                .unwrap_or_else(|| panic!("{command} is registered"));
            for role in d.permitted_roles {
                if !required.contains(role) {
                    required.push(*role);
                }
            }
        }

        let storno = COMMAND_REGISTRY
            .iter()
            .find(|d| d.name == "invoic.stornorechnung.annehmen")
            .expect("the Storno command is registered");
        for role in &required {
            assert!(
                storno.permitted_roles.contains(role),
                "{role:?} can receive a billing invoice but not its Stornorechnung"
            );
        }
        for role in storno.permitted_roles {
            assert!(
                required.contains(role),
                "{role:?} can answer a Stornorechnung but receives no invoice it cancels"
            );
        }
    }

    /// The GaBi Gas billing family reaches **two** roles, and the command that
    /// answers it must permit both.
    ///
    /// One workflow settles all three PIDs: the MGV receives the aggregated
    /// MMM-Rechnung 31007/31008, the BKV the Kapazitätsrechnung 31010. A
    /// descriptor naming one PID must still permit both, or the recipient of
    /// the other cannot answer its own invoices.
    #[test]
    fn the_gabi_billing_family_is_answered_by_the_mgv_and_never_the_bkv() {
        // 31007/31008 reach the MGV; 31010 runs NB → KN (INVOIC AHB 1.0b
        // Kap. 3.1.4), so a BKV receives none of the family.
        for command in ["gabi.rechnung.annehmen", "gabi.rechnung.ablehnen"] {
            assert!(validate_command(command, Some("MGV"), &roles(&["MGV"])).is_ok());
            assert!(
                validate_command(command, Some("BKV"), &roles(&["BKV"])).is_err(),
                "a BKV receives no GaBi Gas invoice and must not answer one with {command}"
            );
        }
    }

    /// …and not by a role that receives none of them.
    #[test]
    fn a_supplier_may_not_answer_a_gabi_gas_invoice() {
        assert!(validate_command("gabi.rechnung.annehmen", Some("LF"), &roles(&["LF"])).is_err());
    }

    #[test]
    fn nb_msb_instance_permits_both_wim_roles() {
        let nb_msb = roles(&["NB", "MSB"]);
        assert!(validate_command("wim.geraetewechsel.beauftragen", Some("NB"), &nb_msb).is_ok());
        assert!(validate_command("wim.geraetewechsel.beauftragen", Some("MSB"), &nb_msb).is_ok());
    }

    #[test]
    fn nb_only_instance_may_not_act_as_msb() {
        let nb = roles(&["NB"]);
        // MSB is permitted by the registry but not configured on this instance.
        assert!(validate_command("wim.geraetewechsel.beauftragen", Some("MSB"), &nb).is_err());
    }

    // ── BKV / ÜNB ────────────────────────────────────────────────────────────

    #[test]
    fn mabis_commands_require_the_published_sending_role() {
        assert_eq!(
            validate_command("mabis.abrechnung.einleiten", None, &roles(&["BKV"])).unwrap(),
            "BKV"
        );
        assert_eq!(
            validate_command(
                "mabis.abrechnung.daten-einreichen",
                Some("BKV"),
                &roles(&["BKV"])
            )
            .unwrap(),
            "BKV"
        );
    }

    #[test]
    fn begleichen_is_multi_role_bkv_and_uenb() {
        // begleichen permits BKV and ÜNB → marktrolle required.
        assert!(
            validate_command("mabis.abrechnung.begleichen", Some("BKV"), &roles(&["BKV"])).is_ok()
        );
        assert!(
            validate_command("mabis.abrechnung.begleichen", Some("ÜNB"), &roles(&["ÜNB"])).is_ok()
        );
        assert!(validate_command("mabis.abrechnung.begleichen", None, &roles(&["BKV"])).is_err());
    }

    #[test]
    fn uenb_instance_may_not_initiate_mabis() {
        // einleiten resolves to BKV; ÜNB instance not configured for BKV.
        let uenb = roles(&["ÜNB"]);
        assert!(validate_command("mabis.abrechnung.einleiten", None, &uenb).is_err());
    }

    // ── Unknown command ───────────────────────────────────────────────────────

    #[test]
    fn unknown_command_is_rejected() {
        assert!(validate_command("gpke.nonexistent.action", None, &roles(&["LF"])).is_err());
    }

    // ── MABIS billing dispatch ──────────────────────────────────────
    //
    // These tests exercise the full `dispatch_command` path for the three MABIS
    // billing commands, which must not fall through to the `NotImplemented`
    // catch-all.

    /// Build a minimal `CommandsApiState` backed by an in-memory store.
    ///
    /// Uses the same wiring as `main.rs` but with `SlateDbStore::open_in_memory()`
    /// so no filesystem setup is required.  Cedar keys are omitted — dispatch
    /// tests call `dispatch_command` directly, bypassing the HTTP auth layer.
    async fn mabis_dispatch_state(marktrollen: &[&str]) -> CommandsApiState {
        let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("open in-memory SlateDB");
        let cedar = Arc::new(
            CedarAuthorizer::new(
                vec![],
                None,
                None,
                None,
                crate::cedar_authz::DefaultPolicy::PermitAll,
            )
            .expect("cedar build"),
        );
        CommandsApiState {
            tenant_id: TenantId::from_tenant("4033872000022"),
            tenant: "stadtwerke-test".to_owned(),
            parties: crate::party_registry::MpIdRegistry::single("4033872000022"),
            configured_marktrollen: marktrollen.iter().map(|s| s.to_uppercase()).collect(),
            max_body_bytes: 1_048_576,
            snapshot_interval: 100,
            cedar,
            snapshot_store: store.as_snapshot_store(),
            malo_cache: Arc::new(SlateDbMaloCache::new(
                store.clone(),
                TenantId::from_tenant("4033872000022"),
            )),
            maloid_result_cache: MaloIdentResultCache::new(store.clone()),
            store: Arc::new(store),
            marktd_client: None,
        }
    }

    /// The Bilanzierungsmonat that is open for filing today, so the tests do
    /// not go stale as the calendar moves.
    ///
    /// A settlement accepts versions only inside its Erstaufschlag or clearing
    /// window (Kap. 3.10 Tabelle 2), so a hard-coded month would start failing
    /// the moment its KBKA closed. Two months back is still open for every
    /// Summenzeitreihe in the table — the KBKA runs to the end of the 7. Monat —
    /// whichever phase of it the day happens to fall in.
    fn offener_bilanzierungsmonat() -> String {
        let heute = mako_fristen::heute();
        let mut d = heute.replace_day(1).expect("day 1 exists");
        for _ in 0..2 {
            d = d
                .checked_sub(time::Duration::days(1))
                .expect("date underflow")
                .replace_day(1)
                .expect("day 1 exists");
        }
        format!("{}-{:02}", d.year(), u8::from(d.month()))
    }

    fn mabis_einleiten_payload(version: &str) -> serde_json::Value {
        serde_json::json!({
            // SG10 CAV Z99 — BK-SZR (Kategorie B) auf Ebene Bilanzierungsgebiet.
            "zeitreihe":          "Z99",
            "mabis_zp_id":        "DE0001111222233334444555566667777",
            "bilanzierungsmonat": offener_bilanzierungsmonat(),
            "version":            version,
            "biko_id":            "10YDE-VE-------2",
            "absender_mp_id":     "9900357000004",
        })
    }

    /// `mabis.abrechnung.einleiten` must spawn a new settlement.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_spawns_process() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        let outcome = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &mabis_einleiten_payload("20260101120001+00"),
        )
        .await
        .expect("einleiten must succeed");
        assert!(
            matches!(outcome, DispatchOutcome::Spawned { .. }),
            "first einleiten must return Spawned; got: {outcome:?}"
        );
    }

    /// A settlement **accumulates** versions, so a second `einleiten` with a
    /// higher version resumes the existing process rather than being refused.
    ///
    /// That is the whole point of the Clearingphase: more versions arrive.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_accumulates_versions() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &mabis_einleiten_payload("20260101120001+00"),
        )
        .await
        .expect("first einleiten");
        let second = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &mabis_einleiten_payload("20260101120002+00"),
        )
        .await
        .expect("a higher version must be accepted");
        assert!(
            matches!(second, DispatchOutcome::Dispatched { .. }),
            "a second version must resume the settlement; got: {second:?}"
        );
    }

    /// Kap. 3.8.2 — versions ascend, so a repeated one is refused.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_refuses_a_repeated_version() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        let payload = mabis_einleiten_payload("20260101120001+00");
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &payload,
        )
        .await
        .expect("first einleiten");
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "mabis.abrechnung.einleiten",
                &payload
            )
            .await
            .is_err(),
            "the same version twice is a filing error, not a redelivery"
        );
    }

    /// An unknown `zeitreihe` code is refused rather than defaulted: eleven
    /// Summenzeitreihen share PID 13003's activation codes and five of them owe
    /// no answer, so a wrong guess invents or drops an obligation.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_refuses_an_unknown_zeitreihe() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        let mut payload = mabis_einleiten_payload("20260101120001+00");
        payload["zeitreihe"] = serde_json::json!("ZZZ");
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "mabis.abrechnung.einleiten",
                &payload
            )
            .await
            .is_err()
        );
    }

    /// A version that is not an Erstellungszeitpunkt is refused: it is the key
    /// the BIKO matches on, and a repaired one no longer matches.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_refuses_a_non_timestamp_version() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        for bad in ["1", "vorlaeufig", "2026010112000100"] {
            let payload = mabis_einleiten_payload(bad);
            assert!(
                dispatch_command(
                    &state,
                    mako_engine::envelope::Akteur::System,
                    "mabis.abrechnung.einleiten",
                    &payload
                )
                .await
                .is_err(),
                "version {bad:?} must be refused"
            );
        }
    }

    /// A Prüfmitteilung may only ride an outbound PID (21000/21001/21005).
    #[tokio::test]
    async fn dispatch_mabis_daten_einreichen_refuses_an_inbound_pid() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &mabis_einleiten_payload("20260101120001+00"),
        )
        .await
        .expect("einleiten");
        for pid in [21002, 21003, 21004] {
            assert!(
                dispatch_command(
                    &state,
                    mako_engine::envelope::Akteur::System,
                    "mabis.abrechnung.daten-einreichen",
                    &serde_json::json!({
                        "mabis_zp_id":        "DE0001111222233334444555566667777",
                        "bilanzierungsmonat": offener_bilanzierungsmonat(),
                        "version":            "20260101120001+00",
                        "pid":                pid,
                    }),
                )
                .await
                .is_err(),
                "PID {pid} is inbound"
            );
        }
    }

    /// `mabis.abrechnung.begleichen` closes the clearing window.
    ///
    /// It does **not** set a Datenstatus: that is assigned exclusively by the
    /// BIKO (Kap. 3.8.3) and arrives as IFTSTA 21003/21004.
    #[tokio::test]
    async fn dispatch_mabis_begleichen_routes_to_process() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &mabis_einleiten_payload("20260101120001+00"),
        )
        .await
        .expect("einleiten");
        let outcome = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.begleichen",
            &serde_json::json!({
                "mabis_zp_id":        "DE0001111222233334444555566667777",
                "bilanzierungsmonat": offener_bilanzierungsmonat(),
                "lauf":               "bka",
            }),
        )
        .await
        .expect("begleichen must succeed");
        assert!(
            matches!(outcome, DispatchOutcome::Dispatched { .. }),
            "begleichen must return Dispatched; got: {outcome:?}"
        );
    }

    /// `netzzugang.energysharing.registrieren` (§20b Abs. 2 Nr. 3) must
    /// validate the payload, enqueue a `NetzzugangAntrag` outbox message and
    /// return `Spawned` — the sender then delivers it with outbox semantics.
    #[tokio::test]
    async fn dispatch_netzzugang_registrierung_enqueues_outbox_antrag() {
        use mako_engine::outbox::OutboxStore as _;
        let state = mabis_dispatch_state(&["LF"]).await;

        // Missing required fields → InvalidPayload.
        let err = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "netzzugang.energysharing.registrieren",
            &serde_json::json!({ "netzanschluss_id": "NA-1" }),
        )
        .await
        .expect_err("incomplete payload must be rejected");
        assert!(matches!(err, DispatchError::InvalidPayload(_)), "{err:?}");

        // Complete payload → Spawned + one outbox message with the antrag.
        let outcome = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "netzzugang.energysharing.registrieren",
            &serde_json::json!({
                "netzanschluss_id": "NA-1",
                "nb_mp_id": "9900001000001",
                "antragsteller_ref": "kunde-42",
                "details": { "vereinbarung_ref": "ES-2026-001" },
            }),
        )
        .await
        .expect("registrieren must succeed");
        assert!(
            matches!(outcome, DispatchOutcome::Spawned { .. }),
            "{outcome:?}"
        );

        let pending = state
            .store
            .pending(
                10,
                time::OffsetDateTime::now_utc() + time::Duration::minutes(1),
            )
            .await
            .expect("outbox pending");
        let msg = pending
            .iter()
            .find(|m| m.message_type.as_ref() == crate::netzzugang::NETZZUGANG_MESSAGE_TYPE)
            .expect("NetzzugangAntrag outbox message enqueued");
        let antrag: NetzzugangAntrag =
            serde_json::from_value(msg.payload.clone()).expect("payload is a NetzzugangAntrag");
        assert_eq!(
            antrag.antrag_typ,
            NetzzugangAntragTyp::EnergySharingVereinbarung
        );
        assert_eq!(antrag.aktion, NetzzugangAktion::Registrierung);
        assert_eq!(antrag.status, NetzzugangStatus::Erfasst);
        assert_eq!(msg.recipient.as_ref(), "9900001000001");
    }

    /// The two Bestellung use cases (§20b Abs. 2 Nr. 1/2) require a valid
    /// `aktion` from the statutory triple.
    #[tokio::test]
    async fn dispatch_netzzugang_bestellung_validates_the_aktion() {
        let state = mabis_dispatch_state(&["MSB"]).await;
        let base = serde_json::json!({
            "netzanschluss_id": "NA-2",
            "nb_mp_id": "9900001000001",
            "antragsteller_ref": "kunde-7",
        });

        let mut bad = base.clone();
        bad["aktion"] = "stornierung".into();
        let err = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "netzzugang.zaehlpunktanordnung.beauftragen",
            &bad,
        )
        .await
        .expect_err("invalid aktion must be rejected");
        assert!(matches!(err, DispatchError::InvalidPayload(_)), "{err:?}");

        let mut ok = base;
        ok["aktion"] = "aenderung".into();
        let outcome = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "netzzugang.verrechnungskonzept.beauftragen",
            &ok,
        )
        .await
        .expect("aenderung must succeed");
        assert!(
            matches!(outcome, DispatchOutcome::Spawned { .. }),
            "{outcome:?}"
        );
    }

    /// `mabis.abrechnung.einleiten` with a missing required field must return
    /// `DispatchError::InvalidPayload`, not `NotImplemented`.
    #[tokio::test]
    async fn dispatch_mabis_einleiten_missing_field_returns_invalid_payload() {
        let state = mabis_dispatch_state(&["BKV"]).await;
        let payload = serde_json::json!({
            // "billing_period" intentionally omitted
            "bkv_id":  "4033872000022",
            "biko_id": "10YDE-VE-------2",
            "version": "vorlaeufig",
        });
        let err = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.abrechnung.einleiten",
            &payload,
        )
        .await
        .expect_err("missing billing_period must return Err");
        assert!(
            matches!(err, DispatchError::InvalidPayload(_)),
            "must be InvalidPayload; got: {err:?}"
        );
    }
}
