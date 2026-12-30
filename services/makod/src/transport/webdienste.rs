//! API-Webdienste Strom server for `makod`.
//!
//! This module wires the `ControlMeasuresHandler`, `MaloIdentHandler`, and
//! `WimOrderHandler` traits from `energy-api` into a single axum [`Router`]
//! that is mounted when `--api-webdienste-addr` is set.
//!
//! ## Architecture
//!
//! `makod` plays three roles on the API-Webdienste Strom server:
//!
//! 1. **NB (Netzbetreiber)** for the MaLo Identification API: the LF sends
//!    `POST /maloId/request/v1`; `makod` looks up the MaLo and delivers the
//!    callback asynchronously via `MaloIdentSender`.
//!
//! 2. **MSB (Messstellenbetreiber)** for the Control Measures API: an NB or LF
//!    sends `POST /steuerbefehl/konfiguration/` or `/initialZustand/`; `makod`
//!    spawns a `WimSteuerungsauftragWorkflow` process, returns `202 Accepted`,
//!    and tracks the 5-Werktage response window.
//!
//! 3. **MSB (Messstellenbetreiber)** for the WiM Order API: a NB sends
//!    `POST /wimBestellung/v1/anmeldung/`; `makod` spawns a
//!    `WimDeviceChangeWorkflow` process (PID 55042 — WiM MSB Anmeldung Strom; REST
//!    channel for the same process family as UTILMD 55042),
//!    returns `202 Accepted`, and tracks the 5-Werktage Antwortfrist of PID 55042
//!    (BK6-24-174 Anlage 2a Kap. 2.3.2 Nr. 2).
//!
//! ## API surface
//!
//! | API                    | Path prefix              | Handler trait             |
//! |------------------------|--------------------------|---------------------------|
//! | Control Measures v1    | `/steuerbefehl/`         | `ControlMeasuresHandler`  |
//! | MaLo Identification v1 | `/maloId/`               | `MaloIdentHandler`        |
//! | WiM Order v1           | `/wimBestellung/v1/`     | `WimOrderHandler`         |
//!
//! ## Authentication and caller identity
//!
//! Two separate things, both required.
//!
//! **Authorization to reach the port.** Every route sits behind bearer/OIDC
//! authentication plus the Cedar `UseWebdienste` action. This is on by default;
//! `--webdienste-allow-unauthenticated` removes it for deployments that
//! terminate mTLS at a fronting proxy and enforce access there, and `makod`
//! refuses to start the port without either.
//!
//! The mTLS proxy supplies the caller in [`CLIENT_MP_ID_HEADER`] and strips
//! client-supplied copies. WiM and MaLo-ID claims must match that identity.

use std::sync::Arc;

use crate::api_bridge::{location_id_to_domain, party_id_to_marktpartner};
use axum::Router;
use energy_api::models::electricity::{IdentificationParameter, WimAnmeldungRequest};
use energy_api::server::{control_measures, malo_ident, wim_order};
use mako_engine::ids::InboxClaimId;
use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId};
use mako_engine::inbox::{InboxClaim, InboxStore as _};
use mako_engine::outbox::OutboxMessage;
use mako_engine::store_slatedb::SlateDbStore;
use mako_engine::types::MeLo;
use mako_wim::geraetewechsel::{
    DeviceChangeCommand, WORKFLOW_NAME as DEVICE_CHANGE_WORKFLOW_NAME, WimDeviceChangeWorkflow,
};
use mako_wim::steuerungsauftrag::{
    SteuerungsauftragCommand, WORKFLOW_NAME as STEUERUNGSAUFTRAG_WORKFLOW_NAME,
    WimSteuerungsauftragWorkflow,
};
use serde_json::json;

// ── Caller identity ───────────────────────────────────────────────────────────

/// Header naming the Marktpartner-ID of the calling market participant.
///
/// The BDEW API-Webdienste identify the caller by their mTLS client
/// certificate, which is validated and terminated by the fronting proxy. The
/// proxy forwards the certificate's Marktpartner-ID in this header; nothing in
/// the request body carries it, because the specification does not put it there.
pub const CLIENT_MP_ID_HEADER: &str = "x-mako-client-mp-id";

/// Whether the deployment has declared that a proxy sets
/// [`CLIENT_MP_ID_HEADER`] and strips any copy the client sent.
#[derive(Clone, Copy)]
pub struct TrustClientMpId(pub bool);

tokio::task_local! {
    /// Marktpartner-ID of the authenticated caller for the current request.
    ///
    /// A task-local rather than a handler argument because the `energy-api`
    /// handler traits take only the request's business fields — the transport
    /// identity is deliberately outside their signatures. Same shape as the
    /// engine's `traceparent` propagation.
    static CLIENT_MP_ID: Option<String>;
}

/// Marktpartner-ID of the caller, when the proxy supplied one.
fn caller_mp_id() -> Option<String> {
    CLIENT_MP_ID.try_with(Clone::clone).ok().flatten()
}

fn caller_mismatch_error(caller: &str, claimed: &str) -> energy_api::Error {
    tracing::warn!(
        caller_mp_id = %caller,
        claimed_mp_id = %claimed,
        "API-Webdienste: request names a different Marktpartner than the \
         authenticated client certificate — refusing",
    );
    energy_api::Error::Http {
        status: 403,
        // Deliberately generic: the caller already proved possession of a
        // client certificate, so naming which value we expected tells them
        // nothing they do not know, and naming the other party would confirm
        // an identifier they merely guessed.
        body: "the Marktpartner-ID in the request does not match the \
               authenticated client certificate"
            .to_owned(),
    }
}

/// Error returned when a request that must be attributed carries no caller ID.
///
/// Fail-closed on purpose. These endpoints receive **orders**: a §14a EnWG
/// Steuerungsauftrag and a WiM Anmeldung both have to be answered to whoever
/// sent them, and the answer is addressed with this value. Substituting the
/// operator's own Marktpartner-ID produces a confirmation addressed to
/// ourselves: the ordering party is never told the control action was carried
/// out, and the §14a billing event names the wrong party.
fn missing_caller_error() -> energy_api::Error {
    energy_api::Error::Http {
        status: 400,
        body: format!(
            "missing {CLIENT_MP_ID_HEADER}: the calling market participant's \
             Marktpartner-ID must be supplied by the mTLS-terminating proxy. \
             The response to this order is addressed with it, so it cannot be \
             inferred."
        ),
    }
}

// ── MakodApiHandler ───────────────────────────────────────────────────────────

/// Handler state for the API-Webdienste Strom server.
///
/// - `store`          — shared SlateDB instance for inbox idempotency, outbox
///   persistence, and event-sourced workflow dispatch.
/// - `tenant_id`      — the deployment's [`TenantId`], derived from
///   `[deployment] tenant` via [`TenantId::from_tenant`].
///
/// The calling market participant's Marktpartner-ID is **not** state: it
/// arrives per request in [`CLIENT_MP_ID_HEADER`], set by the mTLS-terminating
/// proxy. Holding it on the handler would make every inbound order look as
/// though this operator had sent it.
#[derive(Clone)]
pub struct MakodApiHandler {
    pub store: SlateDbStore,
    pub tenant_id: TenantId,
}

// ── MaloIdentHandler ──────────────────────────────────────────────────────────

impl malo_ident::MaloIdentHandler for MakodApiHandler {
    /// Deliver the lookup result only to the authenticated caller.
    fn on_request(
        &self,
        meta: malo_ident::RequestMeta,
        claimed: Option<rubo4e::identifiers::MarktpartnerId>,
        params: IdentificationParameter,
    ) -> impl std::future::Future<Output = Result<(), energy_api::Error>> + Send {
        let store = self.store.clone();
        let tenant_id = self.tenant_id;
        let caller = caller_mp_id();
        async move {
            use sha2::{Digest as _, Sha256};
            let caller = caller
                .and_then(|id| id.parse::<rubo4e::identifiers::MarktpartnerId>().ok())
                .ok_or_else(missing_caller_error)?;
            if let Some(claimed) = claimed
                && claimed != caller
            {
                return Err(caller_mismatch_error(caller.as_ref(), claimed.as_ref()));
            }
            time::OffsetDateTime::parse(
                &params.identification_date_time,
                &time::format_description::well_known::Rfc3339,
            )
            .map_err(|_| energy_api::Error::Http {
                status: 422,
                body: "Invalid identificationDateTime".into(),
            })?;
            let tx_id = meta.reference_id();
            // The ERP continuation identifies a result by tenant and transaction alone.
            let key = format!("{tenant_id}/{tx_id}");
            let bytes =
                serde_json::to_vec(&(&caller, &params)).map_err(|_| energy_api::Error::Http {
                    status: 422,
                    body: "Invalid identification parameters".into(),
                })?;
            let payload = json!({
                "tx_id": tx_id,
                "tenant_id": tenant_id.to_string(),
                "sender_market_partner_id": caller.to_string(),
                "params": params,
            });
            let msg = OutboxMessage::new(
                StreamId::new("api-webdienste/maloid"),
                ProcessId::new(),
                tenant_id,
                CorrelationId::new(),
                ConversationId::new(),
                EventId::new(),
                "MaloIdentCallback",
                "internal://malo-ident-callback",
                payload,
            );
            match enqueue_callback(&store, &key, &Sha256::digest(bytes), &msg).await {
                Ok(true) => Ok(()),
                Ok(false) => Err(energy_api::Error::Http {
                    status: 409,
                    body: "MaLo-ID request differs from the original transaction".into(),
                }),
                Err(e) => {
                    tracing::error!(%e, "MaLo-ID callback enqueue failed");
                    Err(energy_api::Error::Http {
                        status: 503,
                        body: "Callback store unavailable".into(),
                    })
                }
            }
        }
    }
}

async fn enqueue_callback(
    store: &SlateDbStore,
    key: &str,
    binding: &[u8],
    msg: &OutboxMessage,
) -> Result<bool, mako_engine::error::EngineError> {
    use mako_engine::store_slatedb::KvNamespace;
    const REQUESTS: KvNamespace = KvNamespace::new("malo-ident-request/");
    #[cfg(test)]
    if OUTBOX_FAULT.try_with(|f| *f).unwrap_or(false) {
        return Err(mako_engine::error::EngineError::outbox(
            "injected outbox fault",
        ));
    }
    store.enqueue_bound_once(REQUESTS, key, binding, msg).await
}

#[cfg(test)]
tokio::task_local! {
    /// Test-only fault point: while set, the MaLo-ID callback enqueue fails.
    static OUTBOX_FAULT: bool;
}

/// Claim `key` for this request, mapping a store failure to a 500.
///
/// Fail-closed: a storage error is an error, never "first seen".
async fn claim_inbox(store: &SlateDbStore, key: &str) -> Result<InboxClaim, energy_api::Error> {
    store
        .as_inbox_store()
        .claim(key)
        .await
        .map_err(|e| energy_api::Error::Http {
            status: 500,
            body: format!("inbox error: {e}"),
        })
}

/// Settle `key` as handled, once the request is durably recorded.
///
/// A settlement failure is logged rather than returned: the work is already
/// done, so failing the request would report that nothing happened when
/// something did. The claim's lease expires and a retry is reprocessed, which
/// is the safe direction.
async fn settle_accepted(store: &SlateDbStore, key: &str, claim: InboxClaimId) {
    if let Err(e) = store.as_inbox_store().accept(key, claim).await {
        tracing::error!(inbox_key = %key, error = %e, "inbox accept failed");
    }
}

/// Release `key` because nothing durable recorded the request.
///
/// This is what makes a retry a recovery path: without it the key stays
/// claimed and the caller's next attempt is answered as a duplicate of work
/// that never happened.
async fn settle_abandoned(store: &SlateDbStore, key: &str, claim: InboxClaimId) {
    if let Err(e) = store.as_inbox_store().abandon(key, claim).await {
        tracing::error!(inbox_key = %key, error = %e, "inbox abandon failed");
    }
}

// ── ControlMeasuresHandler ────────────────────────────────────────────────────

impl control_measures::ControlMeasuresHandler for MakodApiHandler {
    /// MSB receives a power-regulation command from NB/LF.
    ///
    /// 1. Inbox idempotency guard — rejects duplicate `tx_id` values.
    /// 2. Spawns a `WimSteuerungsauftragWorkflow` process.
    /// 3. Executes `ReceiveKonfiguration` — writes the `KonfigurationReceived` event.
    /// 4. Returns `Ok(())` → axum sends `202 Accepted`.
    ///
    /// The ERP completes the cycle via:
    /// - `wim.steuerungsauftrag.bestaetigen` — send final positive response
    /// - `wim.steuerungsauftrag.ablehnen`    — send final negative response
    fn on_konfiguration(
        &self,
        meta: control_measures::RequestMeta,
        location_id: energy_api::models::electricity::LocationId,
        command: energy_api::models::electricity::CommandControl,
    ) -> impl std::future::Future<Output = Result<(), energy_api::Error>> + Send {
        let tx_id = meta.reference_id().to_string();
        let store = self.store.clone();
        let tenant_id = self.tenant_id;
        let caller = caller_mp_id();
        async move {
            // Whoever sent the order is who the Endantwort goes back to.
            let sender = caller.ok_or_else(missing_caller_error)?;
            let domain_cmd = SteuerungsauftragCommand::ReceiveKonfiguration {
                tx_id: tx_id.clone(),
                sender_mp_id: party_id_to_marktpartner(sender),
                location_id: location_id_to_domain(&location_id),
                execution_time_from: command.execution_time_from.clone(),
                max_power_kw: command.maximum_power_value.0.clone(),
                execution_time_until: command.execution_time_until.clone(),
                // The BDEW Control Measures `CommandControl` body has three
                // fields — maximum power, from, until — and no
                // Konfigurationsprodukt, so the Konfigurationsprodukt guard is
                // inapplicable on this channel rather than skipped. The AS4
                // ORDERS carries the code and is checked.
                produkt_code: None,
            };

            accept_control(&store, tenant_id, &tx_id, domain_cmd).await
        }
    }

    /// MSB receives a reset command from NB/LF.
    fn on_initial_zustand(
        &self,
        meta: control_measures::RequestMeta,
        location_id: energy_api::models::electricity::LocationId,
        command: energy_api::models::electricity::CommandRegular,
    ) -> impl std::future::Future<Output = Result<(), energy_api::Error>> + Send {
        let tx_id = meta.reference_id().to_string();
        let store = self.store.clone();
        let tenant_id = self.tenant_id;
        let caller = caller_mp_id();
        async move {
            let sender = caller.ok_or_else(missing_caller_error)?;
            let domain_cmd = SteuerungsauftragCommand::ReceiveInitialZustand {
                tx_id: tx_id.clone(),
                sender_mp_id: party_id_to_marktpartner(sender),
                location_id: location_id_to_domain(&location_id),
                execution_time_from: command.execution_time_from.clone(),
            };

            accept_control(&store, tenant_id, &tx_id, domain_cmd).await
        }
    }
}

/// A retry must identify the same authenticated sender, target, operation and terms.
async fn accept_control(
    store: &SlateDbStore,
    tenant: TenantId,
    tx_id: &str,
    command: SteuerungsauftragCommand,
) -> Result<(), energy_api::Error> {
    use mako_engine::{
        event_store::EventStore as _, registry::ProcessRegistry as _, workflow::Workflow as _,
    };
    use mako_wim::steuerungsauftrag::SteuerungsauftragState;
    let key = format!("steuerungsauftrag:{tenant}:{tx_id}");
    let conflict = || energy_api::Error::Http {
        status: 409,
        body: "Control transaction is in flight or differs from its original order".to_owned(),
    };
    let unavailable = |e: mako_engine::error::EngineError| {
        tracing::error!(%e, "Control admission store unavailable");
        energy_api::Error::Http {
            status: 503,
            body: "Control admission store unavailable".to_owned(),
        }
    };
    let claim = match claim_inbox(store, &key).await? {
        InboxClaim::InFlight => return Err(conflict()),
        InboxClaim::Duplicate => None,
        InboxClaim::Claimed(claim) => Some(claim),
    };
    let result = async {
        let mut processes = store
            .as_process_registry()
            .lookup_correlated(tenant, tx_id)
            .await
            .map_err(unavailable)?;
        processes.retain(|p| p.workflow_id.name.as_ref() == STEUERUNGSAUFTRAG_WORKFLOW_NAME);
        if !processes.is_empty() {
            let [process] = processes.as_slice() else {
                return Err(conflict());
            };
            let existing = store.load(process.stream_id()).await.map_err(unavailable)?;
            let expected =
                WimSteuerungsauftragWorkflow::handle(&SteuerungsauftragState::New, command)
                    .map_err(|_| conflict())?;
            if let (Some(first), [admission]) = (existing.first(), expected.events.as_slice())
                && serde_json::to_value(admission).ok().as_ref() == Some(&first.payload)
            {
                return Ok(());
            }
            return Err(conflict());
        }
        if claim.is_none() {
            return Err(conflict());
        }
        spawn_steuerungsauftrag(store.clone(), tenant, tx_id, command)
            .await
            .map_err(unavailable)?;
        Ok(())
    }
    .await;
    if let Some(claim) = claim {
        if result.is_ok() {
            settle_accepted(store, &key, claim).await;
        } else {
            settle_abandoned(store, &key, claim).await;
        }
    }
    result
}

// ── WimOrderHandler ───────────────────────────────────────────────────────────

impl wim_order::WimOrderHandler for MakodApiHandler {
    /// Admit a WiM order once per authenticated sender and original transaction.
    fn on_anmeldung(
        &self,
        meta: wim_order::RequestMeta,
        request: WimAnmeldungRequest,
    ) -> impl std::future::Future<Output = Result<(), energy_api::Error>> + Send {
        let store = self.store.clone();
        let tenant_id = self.tenant_id;
        let caller = caller_mp_id();
        async move {
            let tx_id = meta.reference_id().to_string();
            let claimed = request.netzbetreiber_id.to_string();
            let caller = caller.ok_or_else(missing_caller_error)?;
            if caller != claimed {
                return Err(caller_mismatch_error(&caller, &claimed));
            }

            let process_date = time::Date::parse(
                &request.process_date,
                time::macros::format_description!("[year]-[month]-[day]"),
            )
            .map_err(|_| energy_api::Error::Http {
                status: 422,
                body: "processDate must be a calendar date in YYYY-MM-DD format".into(),
            })?;

            use sha2::{Digest as _, Sha256};
            rubo4e::identifiers::MeloId::new(&request.melo_id).map_err(|_| {
                energy_api::Error::Http {
                    status: 422,
                    body: "Invalid Messlokation".into(),
                }
            })?;
            let key = format!("wim-order:{caller}:{tx_id}");
            let bytes = serde_json::to_vec(&request).map_err(|_| energy_api::Error::Http {
                status: 422,
                body: "Invalid WiM order".into(),
            })?;
            let fingerprint = format!("wim-request:{tx_id}:{}", hex::encode(Sha256::digest(bytes)));
            let sender_mp_id = party_id_to_marktpartner(caller);
            let melo_id = MeLo::new(&*request.melo_id);
            use energy_api::models::electricity::WimDeviceCategory;
            let category = match request.device_category {
                WimDeviceCategory::IMSys => "iMSys",
                WimDeviceCategory::Mme => "mME",
                WimDeviceCategory::MmeKme => "mME+KME",
            };
            let domain_cmd = DeviceChangeCommand::ReceiveRestOrder {
                tx_id: tx_id.clone(),
                sender_mp_id,
                melo_id,
                device_category: category.into(),
                process_date,
            };

            accept_wim_order(
                &store,
                tenant_id,
                [&tx_id, &request.melo_id, &key, &fingerprint],
                domain_cmd,
            )
            .await
        }
    }
}

/// Persist the order fingerprint with the process so a retry after a lost inbox
/// settlement can prove acceptance without opening a second answer window.
async fn accept_wim_order(
    store: &SlateDbStore,
    tenant: TenantId,
    correlations: [&str; 4],
    command: DeviceChangeCommand,
) -> Result<(), energy_api::Error> {
    use mako_engine::registry::ProcessRegistry as _;
    let [_, _, key, fingerprint] = correlations;
    let inbox = format!("{tenant}:{key}");
    let conflict = || energy_api::Error::Http {
        status: 409,
        body: "WiM transaction is in flight or differs from its original order".into(),
    };
    let unavailable = |e: mako_engine::error::EngineError| {
        tracing::error!(%e, "WiM admission store unavailable");
        energy_api::Error::Http {
            status: 503,
            body: "WiM admission store unavailable".into(),
        }
    };
    let claim = match claim_inbox(store, &inbox).await? {
        InboxClaim::InFlight => return Err(conflict()),
        InboxClaim::Duplicate => None,
        InboxClaim::Claimed(id) => Some(id),
    };
    let result = async {
        let registry = store.as_process_registry();
        let owners = registry
            .lookup_correlated(tenant, key)
            .await
            .map_err(unavailable)?;
        match owners.as_slice() {
            [] if claim.is_some() => {
                spawn_device_change(store.clone(), tenant, &correlations, command)
                    .await
                    .map_err(unavailable)?;
                Ok(())
            }
            [owner] if owner.workflow_id.name.as_ref() == DEVICE_CHANGE_WORKFLOW_NAME => {
                let matches = registry
                    .lookup_correlated(tenant, fingerprint)
                    .await
                    .map_err(unavailable)?;
                if matches.as_slice() == std::slice::from_ref(owner) {
                    Ok(())
                } else {
                    Err(conflict())
                }
            }
            _ => Err(conflict()),
        }
    }
    .await;
    if let Some(id) = claim {
        if result.is_ok() {
            settle_accepted(store, &inbox, id).await;
        } else {
            settle_abandoned(store, &inbox, id).await;
        }
    }
    result
}

/// The business-answer Frist for the order this command opens.
///
/// The MSB-Wechsel windows differ per Prüfidentifikator (BK6-24-174 WiM Teil 1):
/// 55039 → 3 WT, 55042 → 5 WT, 55051 → 7 WT, 55168 → 1 WT. `mako_wim` owns the
/// table so the REST and AS4 doors cannot drift apart.
///
/// `ReceiveRestOrder` carries no PID on the wire — the workflow stamps it with
/// 55042 (Anmeldung MSB), so this reads the same value rather than falling
/// through to the default. Commands with no request PID at all fall back to
/// 5 WT, the Anmeldung's value and the most common order.
fn device_change_frist_wt(command: &DeviceChangeCommand) -> u32 {
    let pid = match command {
        DeviceChangeCommand::ReceiveUtilmd { pid, .. }
        | DeviceChangeCommand::InitiateDeviceChange { pid, .. } => Some(pid.as_u32()),
        // `ReceiveRestOrder` is the /wimBestellung REST door; the workflow
        // stamps PID 55042 on it (`geraetewechsel.rs`).
        DeviceChangeCommand::ReceiveRestOrder { .. } => Some(55_042),
        _ => None,
    };
    pid.and_then(mako_wim::antwort_frist_werktage).unwrap_or(5)
}

/// The deadline label that matches the state `command` leaves the process in.
///
/// `WimDeviceChangeWorkflow::on_deadline` is keyed on `(label, state)` and
/// answers `None` to any label it does not know — a mismatch produces a
/// deadline that fires into the void and never transitions the process. The two
/// windows are also different obligations: `ANTWORT_FRIST_WINDOW_LABEL` is
/// *our* answer on an order we received, `AUFTRAG_ANTWORT_WINDOW_LABEL` is the
/// counterparty's answer on an order we sent.
fn device_change_window_label(command: &DeviceChangeCommand) -> &'static str {
    match command {
        // We sent the order → `AuftragGesendet`; the counterparty owes us.
        DeviceChangeCommand::InitiateDeviceChange { .. } => {
            mako_wim::geraetewechsel::AUFTRAG_ANTWORT_WINDOW_LABEL
        }
        // We received the order → `Initiated`; we owe the answer.
        _ => mako_wim::geraetewechsel::ANTWORT_FRIST_WINDOW_LABEL,
    }
}

/// Spawn a `WimDeviceChangeWorkflow` process for an inbound REST order
/// (`/wimBestellung/v1/anmeldung/`) and execute the first command.
///
/// Writes the per-PID answer deadline and the `tx_id` correlation key in the
/// spawn's own batch.
async fn spawn_device_change(
    store: SlateDbStore,
    tenant_id: TenantId,
    correlations: &[&str],
    command: DeviceChangeCommand,
) -> Result<ProcessId, mako_engine::error::EngineError> {
    use mako_engine::version::WorkflowId;

    let fv = latest_format_version();
    let workflow_id = WorkflowId::new(DEVICE_CHANGE_WORKFLOW_NAME, fv);

    // Business-answer Frist, sized from the order's own Prüfidentifikator —
    // 55039 → 3 WT, 55042 → 5 WT, 55051 → 7 WT, 55168 → 1 WT (BK6-24-174 WiM
    // Teil 1, Kap. 2.2.2 / 2.3.2 / 2.4.2 / 2.5.2). This REST door has to agree
    // with the AS4 door; a flat 5 WT here would give the same order two
    // different deadlines depending on which transport it arrived on.
    //
    // deadline_at_werktage runs to the end of the due Werktag in
    // Europe/Berlin, correctly handling CET/CEST transitions.
    let frist_wt = device_change_frist_wt(&command);
    let due_at = mako_fristen::deadline_at_werktage(
        time::OffsetDateTime::now_utc(),
        frist_wt,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    let label = device_change_window_label(&command);
    crate::commands_api::als(
        mako_engine::envelope::Akteur::System,
        crate::commands_api::spawn_process::<WimDeviceChangeWorkflow>(
            &std::sync::Arc::new(store),
            tenant_id,
            workflow_id,
            command,
            &[(label, due_at)],
            correlations,
        ),
    )
    .await
}

/// Spawn a `WimSteuerungsauftragWorkflow` process for an inbound Control
/// Measures order and execute the first command.
///
/// Stamps the latest format version in force and writes the 5-Werktage
/// confirmation deadline and the `tx_id` correlation key in the spawn's own
/// batch.
async fn spawn_steuerungsauftrag(
    store: SlateDbStore,
    tenant_id: TenantId,
    tx_id: &str,
    command: SteuerungsauftragCommand,
) -> Result<ProcessId, mako_engine::error::EngineError> {
    use mako_engine::version::WorkflowId;

    let fv = latest_format_version();
    let workflow_id = WorkflowId::new(STEUERUNGSAUFTRAG_WORKFLOW_NAME, fv);

    // The API-Webdienste channel states no Frist for the Steuerungsauftrag; the
    // 5 Werktage are mako's operating convention (`mako_wim::steuerungsauftrag`),
    // unrelated to the per-PID MSB-Wechsel Fristen above.
    // deadline_at_werktage runs to the end of the due Werktag in
    // Europe/Berlin, correctly handling CET/CEST transitions.
    let due_at = mako_fristen::deadline_at_werktage(
        time::OffsetDateTime::now_utc(),
        5,
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    // Events, the Frist and the `tx_id` key in one write:
    // `wim.steuerungsauftrag.bestaetigen` / `.ablehnen` find the process only
    // by `tx_id`.
    // An inbound order from the counterparty: the system acts.
    crate::commands_api::als(
        mako_engine::envelope::Akteur::System,
        crate::commands_api::in_rolle(
            "MSB",
            crate::commands_api::spawn_process::<WimSteuerungsauftragWorkflow>(
                &std::sync::Arc::new(store),
                tenant_id,
                workflow_id,
                command,
                &[(
                    mako_wim::steuerungsauftrag::STEUERUNGSAUFTRAG_DEADLINE_LABEL,
                    due_at,
                )],
                &[tx_id],
            ),
        ),
    )
    .await
}

/// The latest BDEW format version **in force today**, for stamping an outbound
/// process.
///
/// Not simply the registry's newest: a profile is compiled in as soon as BDEW
/// publishes it, six months before its Anwendungszeitpunkt (Allgemeine
/// Festlegungen 6.1d Kap. 2.5). EDIFACT has no Übergangsfrist, so a message
/// stamped with the next release before its Stichtag is refused by the
/// counterparty — the registry is filtered to `valid_from <= heute()` first.
fn latest_format_version() -> mako_engine::version::FormatVersion {
    edi_energy::registry::ReleaseRegistry::global()
        .format_versions_in_force_on(mako_fristen::heute())
        .into_iter()
        .filter_map(|s| mako_engine::version::FormatVersion::parse(&s).ok())
        .max()
        .unwrap_or_else(|| {
            mako_engine::version::FormatVersion::parse("FV2025-10-01")
                .expect("fallback FV is valid")
        })
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build the axum [`Router`] for the API-Webdienste Strom server.
///
/// Both the Control Measures and MaLo Identification APIs are mounted on the
/// same port.
pub fn router(handler: Arc<MakodApiHandler>) -> Router {
    Router::new()
        .merge(control_measures::router_behind_verifier(Arc::clone(
            &handler,
        )))
        .merge(malo_ident::router(Arc::clone(&handler)))
        .merge(wim_order::router(handler))
}

/// Assemble the `:8090` application: routes, body limit, and — unless `auth`
/// is `None` — the bearer/OIDC + Cedar authentication layer.
///
/// This exists as a function rather than inline wiring because it *is* the
/// access-control decision for the port. Composed at the call site, the only
/// way to test that `:8090` rejects an anonymous request would be to rebuild
/// the same layer stack in the test, which proves the test's copy correct and
/// says nothing about the binary's.
///
/// `auth: None` corresponds to `--webdienste-allow-unauthenticated` and leaves
/// every route open — valid only behind a proxy terminating mTLS against the
/// BDEW PKI CA.
///
/// `trust_client_mp_id_header` decides whether the caller's Marktpartner-ID is
/// read from [`CLIENT_MP_ID_HEADER`]. False, the header is ignored and a
/// handler that needs a caller refuses, because nothing distinguishes a proxy's
/// assertion from a value the client set itself.
///
/// `signers` are the SM-PKI certificates a request's content signature must be
/// issued under.
///
/// Health routes are deliberately **not** included: the caller merges them
/// afterwards so that Kubernetes probes stay reachable without a token.
pub fn build_app(
    handler: Arc<MakodApiHandler>,
    auth: Option<WebdiensteAuthState>,
    max_body_bytes: usize,
    trust_client_mp_id_header: bool,
    signers: crate::transport::sm_pki::SignerTrust,
) -> Router {
    let routes = router(handler)
        // Innermost, so the handlers only ever see a request whose signature
        // verified.
        .layer(axum::middleware::from_fn_with_state(
            (max_body_bytes, signers),
            content_signature_middleware,
        ))
        .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes))
        // Below the auth layer, so the identity is in scope for the handlers
        // whether or not `makod` itself checks a bearer token.
        .layer(axum::middleware::from_fn_with_state(
            TrustClientMpId(trust_client_mp_id_header),
            client_identity_middleware,
        ));
    match auth {
        Some(state) => routes.layer(axum::middleware::from_fn_with_state(
            state,
            webdienste_auth_middleware,
        )),
        None => routes,
    }
}

// ── Content signature (Inhaltsdatensicherung) ────────────────────────────────

/// Header carrying the Base64 signature value (Regelungen zum Übertragungsweg
/// für API-Webdienste 1.2, Kap. 3.3): `X-BDEW-SIGNATURE`, in the lower case
/// HTTP/2 transmits. The sending side is `energy_api`'s
/// `content_security::HEADER_SIGNATURE`; a test pins the two together.
pub const HEADER_BDEW_SIGNATURE: &str = "x-bdew-signature";
/// Header carrying the Base64 signed digest `Hash(M)`: `X-BDEW-DIGEST` (same
/// chapter).
pub const HEADER_BDEW_DIGEST: &str = "x-bdew-digest";
/// Header carrying the signer's certificate, encoded as RFC 9440 §2.1 does for
/// a TLS certificate: `X-BDEW-CERT` (same chapter).
pub const HEADER_BDEW_CERT: &str = "x-bdew-cert";

/// Verify the content-layer signature of an inbound request before any handler
/// sees it.
///
/// Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3 signs the
/// URI with its query, the RFC 8785 canonical payload, the
/// `creationDateTime` / `transactionId` headers and, when present, the
/// `initialTransactionId` header; the signature, the digest and
/// the signer's certificate travel in [`HEADER_BDEW_SIGNATURE`],
/// [`HEADER_BDEW_DIGEST`] and [`HEADER_BDEW_CERT`]. A request carrying a
/// signature that does not verify against the certificate it names, or whose
/// certificate no configured SM-PKI CA issued, is refused with `401` — a forged
/// or altered order never reaches the workflow.
///
/// What this checks and what it does not:
///
/// - The signature is checked against the public key of the certificate in
///   [`HEADER_BDEW_CERT`], which must be issued under the configured root and
///   Sub-CAs and be inside its validity. Where a proxy names the calling
///   Marktpartner, the certificate's OU must name the same one: anyone in the
///   SM-PKI holds a certificate, only the caller holds the caller's. Revocation
///   is not checked.
/// - The signed URI is rebuilt as `https://{Host}{path?query}`, the URL the
///   caller addressed through the proxy.
/// - A request carrying no signature at all is refused with `401`: Kap. 3.3
///   states „MUST Jede API-Interaktion und der übertragene Payload wird
///   signiert", so an unsigned order is never one a counterparty sent under
///   the Regelungen.
pub async fn content_signature_middleware(
    axum::extract::State((max_body_bytes, signers)): axum::extract::State<(
        usize,
        crate::transport::sm_pki::SignerTrust,
    )>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let refuse = |why: String| {
        tracing::warn!(reason = %why, "API-Webdienste: content signature refused");
        mako_service::ApiError::unauthorized(format!("content signature refused: {why}"))
            .into_response()
    };
    let headers = request.headers();
    let one = |name: &str| mako_service::headers::single_str(headers, name);
    let (signature, digest, cert) = match (
        one(HEADER_BDEW_SIGNATURE),
        one(HEADER_BDEW_DIGEST),
        one(HEADER_BDEW_CERT),
    ) {
        (Ok(None), Ok(None), Ok(None)) => {
            return refuse(format!(
                "{HEADER_BDEW_SIGNATURE}, {HEADER_BDEW_DIGEST} and {HEADER_BDEW_CERT} are \
                 absent — every API-Webdienste interaction is signed"
            ));
        }
        (Ok(Some(s)), Ok(Some(d)), Ok(Some(c))) => (s.to_owned(), d.to_owned(), c.to_owned()),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            return refuse(format!("{} must appear at most once", e.name));
        }
        _ => {
            return refuse(format!(
                "{HEADER_BDEW_SIGNATURE}, {HEADER_BDEW_DIGEST} and {HEADER_BDEW_CERT} \
                 travel together"
            ));
        }
    };
    let (Ok(Some(creation_dt)), Ok(Some(tx_id)), Ok(Some(host))) =
        (one("creationdatetime"), one("transactionid"), one("host"))
    else {
        return refuse("creationDateTime, transactionId and Host are signed inputs".to_owned());
    };
    // Signed „soweit vorhanden": absent, it is not part of `M`.
    let initial_tx_id = match one("initialtransactionid") {
        Ok(v) => v.map(str::to_owned),
        Err(e) => return refuse(format!("{} must appear at most once", e.name)),
    };
    let (creation_dt, tx_id) = (creation_dt.to_owned(), tx_id.to_owned());
    let uri = format!(
        "https://{host}{}",
        request
            .uri()
            .path_and_query()
            .map_or("/", axum::http::uri::PathAndQuery::as_str)
    );
    let key = match der_from_rfc9440(&cert).and_then(|der| {
        signers.check(
            &der,
            caller_mp_id().as_deref(),
            std::time::SystemTime::now(),
        )?;
        energy_api::transport::content_security::certificate_key(&der).map_err(|e| e.to_string())
    }) {
        Ok(k) => k,
        Err(e) => return refuse(e),
    };

    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, max_body_bytes).await else {
        return refuse("the body could not be read".to_owned());
    };
    let canonical = if bytes.is_empty() {
        Vec::new()
    } else {
        let parsed: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => return refuse(format!("the signed payload is not JSON: {e}")),
        };
        match energy_api::transport::content_security::canonical_json(&parsed) {
            Ok(c) => c,
            Err(e) => return refuse(e.to_string()),
        }
    };
    if let Err(e) = energy_api::transport::content_security::verify_request(
        &energy_api::transport::content_security::SignedInputs {
            uri: &uri,
            payload: &canonical,
            creation_date_time: &creation_dt,
            transaction_id: &tx_id,
            initial_transaction_id: initial_tx_id.as_deref(),
        },
        &digest,
        &signature,
        &key,
    ) {
        return refuse(e.to_string());
    }
    let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    next.run(request).await
}

/// The operator's content-signing identity: the EMT.API key and the
/// certificate sent beside it as `X-BDEW-CERT` (Regelungen zum Übertragungsweg
/// für API-Webdienste 1.2, Kap. 3.3).
#[derive(Clone)]
pub struct ContentSigning {
    /// The EMT.API private key.
    pub key: energy_api::transport::content_security::ContentSigningKey,
    /// The DER of the certificate naming its public key.
    pub cert_der: Vec<u8>,
}

impl std::fmt::Debug for ContentSigning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentSigning").finish_non_exhaustive()
    }
}

impl ContentSigning {
    /// Parse the key and certificate PEMs and prove they belong together.
    ///
    /// A certificate naming another key would make every signed request fail
    /// the receiver's check, so the pair is refused here rather than on the
    /// wire.
    ///
    /// # Errors
    ///
    /// When either PEM does not parse, or the certificate's key is not the
    /// signing key's.
    pub fn from_pem(key_pem: &str, cert_pem: &str) -> Result<Self, String> {
        use base64::Engine as _;
        use energy_api::transport::content_security as cs;
        let key = cs::signing_key_from_pem(key_pem).map_err(|e| e.to_string())?;
        let body: String = cert_pem
            .lines()
            .map(str::trim)
            .skip_while(|l| *l != "-----BEGIN CERTIFICATE-----")
            .skip(1)
            .take_while(|l| *l != "-----END CERTIFICATE-----")
            .collect();
        let cert_der = base64::engine::general_purpose::STANDARD
            .decode(body)
            .map_err(|e| format!("signing certificate is not a PEM CERTIFICATE: {e}"))?;
        let named = cs::certificate_key(&cert_der).map_err(|e| e.to_string())?;
        if named != *key.verifying_key() {
            return Err("the signing certificate names a different key".to_owned());
        }
        Ok(Self { key, cert_der })
    }
}

/// The verifying key of a PEM X.509 certificate (its first `CERTIFICATE`
/// block).
///
/// # Errors
///
/// When the PEM holds no certificate or its key is not P-256.
pub(crate) fn verifying_key_from_cert_pem(
    cert_pem: &str,
) -> Result<energy_api::transport::jws::RecordVerifyingKey, String> {
    use base64::Engine as _;
    let body: String = cert_pem
        .lines()
        .map(str::trim)
        .skip_while(|l| *l != "-----BEGIN CERTIFICATE-----")
        .skip(1)
        .take_while(|l| *l != "-----END CERTIFICATE-----")
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|e| format!("not a PEM CERTIFICATE: {e}"))?;
    use p256::pkcs8::DecodePublicKey as _;
    let spki = subject_public_key_info(&der).ok_or("invalid directory signing certificate")?;
    energy_api::transport::jws::RecordVerifyingKey::from_public_key_der(spki)
        .map_err(|e| e.to_string())
}

/// The certificate in an RFC 9440 §2.1 header value: the DER, standard Base64,
/// between colons.
fn der_from_rfc9440(value: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let inner = value
        .trim()
        .strip_prefix(':')
        .and_then(|v| v.strip_suffix(':'))
        .ok_or_else(|| format!("{HEADER_BDEW_CERT} is not an RFC 9440 byte sequence"))?;
    base64::engine::general_purpose::STANDARD
        .decode(inner)
        .map_err(|e| format!("{HEADER_BDEW_CERT} Base64: {e}"))
}

/// The `subjectPublicKeyInfo` of a DER X.509 certificate (RFC 5280 §4.1):
/// `Certificate ::= SEQUENCE { tbsCertificate, … }`, and inside the
/// `tbsCertificate` an optional `[0]` version, then serialNumber, signature,
/// issuer, validity and subject before it.
fn subject_public_key_info(der: &[u8]) -> Option<&[u8]> {
    /// One DER TLV at the front of `b`: (tag, header length, total length).
    fn tlv(b: &[u8]) -> Option<(u8, usize, usize)> {
        let tag = *b.first()?;
        let first = *b.get(1)?;
        let (len, hdr) = if first < 0x80 {
            (usize::from(first), 2)
        } else {
            let n = usize::from(first & 0x7f);
            if n == 0 || n > 4 {
                return None;
            }
            let mut len = 0usize;
            for i in 0..n {
                len = (len << 8) | usize::from(*b.get(2 + i)?);
            }
            (len, 2 + n)
        };
        let total = hdr.checked_add(len)?;
        (total <= b.len()).then_some((tag, hdr, total))
    }
    let (tag, hdr, _) = tlv(der)?;
    if tag != 0x30 {
        return None;
    }
    let cert = &der[hdr..];
    let (tag, hdr, total) = tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let mut tbs = &cert[hdr..total];
    if tbs.first() == Some(&0xa0) {
        let (_, _, t) = tlv(tbs)?;
        tbs = &tbs[t..];
    }
    // serialNumber, signature, issuer, validity, subject.
    for _ in 0..5 {
        let (_, _, t) = tlv(tbs)?;
        tbs = &tbs[t..];
    }
    let (tag, _, t) = tlv(tbs)?;
    (tag == 0x30).then(|| &tbs[..t])
}

/// Bearer/OIDC authentication state for the `:8090` API-Webdienste port.
#[derive(Clone)]
pub struct WebdiensteAuthState {
    /// Cedar-based authenticator/authorizer.
    pub cedar: Arc<crate::cedar_authz::CedarAuthorizer>,
    /// Operator tenant (`[deployment] tenant`) — the Cedar resource scope.
    pub tenant: Arc<str>,
}

/// Scope the caller's Marktpartner-ID into the `CLIENT_MP_ID` task-local for
/// the request.
///
/// Runs on every `:8090` request, including when the auth layer is disabled
/// because a fronting proxy terminates mTLS — that proxy is exactly what sets
/// the header, so the identity must be read whether or not `makod` also checks
/// a bearer token.
///
/// A malformed value is dropped rather than propagated: the handlers treat a
/// missing caller as a refusal, which is the safe reading of "the proxy did not
/// give me a usable identity".
///
/// A **repeated** header is refused outright instead. The value decides whose
/// name a § 14a Steuerungsauftrag or a WiM Anmeldung is placed in, so resolving
/// it first-wins would let a second copy ride along behind the proxy's — the
/// same reason every other identity header here goes through
/// [`mako_service::headers::single_str`].
pub async fn client_identity_middleware(
    axum::extract::State(TrustClientMpId(trusted)): axum::extract::State<TrustClientMpId>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    if !trusted {
        // No proxy has declared itself, so the header is the caller's own claim
        // about which Marktpartner it is. Scope `None`: the handlers treat an
        // absent caller as a refusal, which is the safe reading.
        return CLIENT_MP_ID.scope(None, next.run(request)).await;
    }
    let raw = match mako_service::headers::single_str(request.headers(), CLIENT_MP_ID_HEADER) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(header = %e.name, count = e.count, "API-Webdienste: repeated caller-identity header — refusing");
            return mako_service::ApiError::bad_request(format!(
                "{CLIENT_MP_ID_HEADER} must appear at most once"
            ))
            .into_response();
        }
    };
    let mp_id = raw
        .map(str::trim)
        .filter(|v| {
            (v.len() == 13 && v.bytes().all(|b| b.is_ascii_digit()))
                || (v.len() == 16 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        })
        .map(str::to_owned);
    CLIENT_MP_ID.scope(mp_id, next.run(request)).await
}

/// Authentication middleware for every `:8090` route.
///
/// The BDEW API-Webdienste specification requires authenticated access. The
/// caller must present a bearer token (named key or OIDC JWT) and hold the
/// Cedar `UseWebdienste` action; the body-size limit is applied by the caller
/// via [`axum::extract::DefaultBodyLimit`].
pub async fn webdienste_auth_middleware(
    axum::extract::State(state): axum::extract::State<WebdiensteAuthState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let Some(identity) = state.cedar.authenticate(request.headers()) else {
        return mako_service::ApiError::unauthorized(
            "Authorization: Bearer <token> required for API-Webdienste",
        )
        .into_response();
    };
    if !state.cedar.authorize_webdienste(
        &identity,
        &crate::cedar_authz::WebdiensteResource {
            tenant: &state.tenant,
        },
    ) {
        return mako_service::ApiError::forbidden("UseWebdienste permission denied")
            .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod header_name_tests {
    use energy_api::transport::content_security as cs;

    /// The headers `makod` reads are the ones `energy-api` writes: the
    /// published names of Kap. 3.3, compared case-insensitively as HTTP does.
    #[test]
    fn the_verified_headers_are_the_ones_energy_api_signs() {
        for (read, written) in [
            (super::HEADER_BDEW_DIGEST, cs::HEADER_DIGEST),
            (super::HEADER_BDEW_SIGNATURE, cs::HEADER_SIGNATURE),
            (super::HEADER_BDEW_CERT, cs::HEADER_CERT),
        ] {
            assert!(read.eq_ignore_ascii_case(written), "{read} vs {written}");
        }
    }
}

#[cfg(test)]
mod retry_tests {
    //! A request whose work fails after its inbox claim must be processed when
    //! the caller retries the same `transactionId`; one whose work completed
    //! must answer the retry as a duplicate.
    //!
    //! The order is the whole mechanism: a handler that accepts the claim
    //! before the work succeeds answers every retry of a failed request as a
    //! duplicate of work that never happened, and the caller stops retrying.

    use energy_api::server::control_measures::ControlMeasuresHandler as _;
    use energy_api::server::malo_ident::MaloIdentHandler as _;
    use energy_api::server::wim_order::WimOrderHandler as _;
    use mako_engine::outbox::OutboxStore as _;
    use mako_engine::registry::ProcessRegistry as _;

    use super::*;

    const TENANT: &str = "9900357000004";
    const CALLER: &str = "9900001000001";
    const TX: &str = "f81d4fae-7dec-11d0-a765-00a0c91e6bf6";

    fn request_meta() -> control_measures::RequestMeta {
        control_measures::RequestMeta {
            transaction_id: TX.parse().unwrap(),
            initial_transaction_id: None,
            creation_date_time: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    async fn store() -> SlateDbStore {
        SlateDbStore::open_in_memory()
            .await
            .expect("open in-memory SlateDB")
    }

    fn handler(store: SlateDbStore) -> MakodApiHandler {
        MakodApiHandler {
            store,
            tenant_id: TenantId::from_tenant(TENANT),
        }
    }

    /// Every write to a fresh stream is refused, so a spawn fails in the
    /// store, after the claim.
    fn failing(store: &SlateDbStore) -> MakodApiHandler {
        handler(store.clone().with_max_stream_events(0))
    }

    async fn processes_under(store: &SlateDbStore, key: &str) -> usize {
        store
            .as_process_registry()
            .lookup_correlated(TenantId::from_tenant(TENANT), key)
            .await
            .expect("lookup")
            .len()
    }

    fn location() -> energy_api::models::electricity::LocationId {
        serde_json::from_value(serde_json::json!("E1234848431")).expect("NeLo")
    }

    fn control() -> energy_api::models::electricity::CommandControl {
        serde_json::from_value(serde_json::json!({
            "maximumPowerValue": "4.2",
            "executionTimeFrom": "2026-09-01T00:00:00Z",
        }))
        .expect("CommandControl")
    }

    fn regular() -> energy_api::models::electricity::CommandRegular {
        serde_json::from_value(serde_json::json!({
            "executionTimeFrom": "2026-09-01T00:00:00Z",
        }))
        .expect("CommandRegular")
    }

    fn anmeldung() -> WimAnmeldungRequest {
        serde_json::from_value(serde_json::json!({
            "meloId": "DE0001234567890123456789012345678",
            "netzbetreiberId": CALLER.parse::<i64>().expect("13 digits"),
            "processDate": "2026-10-01",
            "deviceCategory": "iMSys",
        }))
        .expect("WimAnmeldungRequest")
    }

    fn identification() -> IdentificationParameter {
        serde_json::from_value(serde_json::json!({
            "identificationDateTime": "2026-09-30T22:00:00Z",
            "energyDirection": "consumption",
            "identificationParameterAddress": {},
        }))
        .expect("IdentificationParameter")
    }

    /// Run `call` with the caller identity in scope. Pass an `async` block
    /// that makes the handler call: the handlers read the identity when they
    /// are called, not when their future is polled.
    async fn as_caller<F: std::future::Future>(call: F) -> F::Output {
        CLIENT_MP_ID.scope(Some(CALLER.to_owned()), call).await
    }

    #[tokio::test]
    async fn konfiguration_is_processed_on_retry_after_a_failure() {
        let store = store().await;
        let first = as_caller(async {
            failing(&store)
                .on_konfiguration(request_meta(), location(), control())
                .await
        })
        .await;
        assert!(first.is_err(), "the spawn failed, so the request failed");
        assert_eq!(processes_under(&store, TX).await, 0);

        as_caller(async {
            handler(store.clone())
                .on_konfiguration(request_meta(), location(), control())
                .await
        })
        .await
        .expect("the retry is processed, not answered as a duplicate");
        assert_eq!(processes_under(&store, TX).await, 1);

        as_caller(async {
            handler(store.clone())
                .on_konfiguration(request_meta(), location(), control())
                .await
        })
        .await
        .expect("a completed request answers its retry as a duplicate");
        assert_eq!(processes_under(&store, TX).await, 1, "no second process");
    }

    #[tokio::test]
    async fn conflicting_control_retries_preserve_only_the_admitted_operation() {
        let store = store().await;
        let h = handler(store.clone());
        as_caller(async {
            h.on_konfiguration(request_meta(), location(), control())
                .await
        })
        .await
        .unwrap();
        let retry = || control_measures::RequestMeta::new(Some(request_meta().transaction_id));
        as_caller(async { h.on_konfiguration(retry(), location(), control()).await })
            .await
            .unwrap();
        let other_sender = CLIENT_MP_ID
            .scope(Some("9900000000003".into()), async {
                h.on_konfiguration(retry(), location(), control()).await
            })
            .await;
        let release =
            as_caller(async { h.on_initial_zustand(retry(), location(), regular()).await }).await;
        let mut changed = control();
        changed.maximum_power_value.0 = "8.400".into();
        let limit =
            as_caller(async { h.on_konfiguration(retry(), location(), changed).await }).await;
        for result in [other_sender, release, limit] {
            assert!(matches!(
                result,
                Err(energy_api::Error::Http { status: 409, .. })
            ));
        }
        let processes = store
            .as_process_registry()
            .lookup_correlated(TenantId::from_tenant(TENANT), TX)
            .await
            .unwrap();
        let [process] = processes.as_slice() else {
            panic!("expected exactly one process")
        };
        assert_eq!(process.rolle.as_deref(), Some("MSB"));
    }

    #[tokio::test]
    async fn initial_zustand_is_processed_on_retry_after_a_failure() {
        let store = store().await;
        let first = as_caller(async {
            failing(&store)
                .on_initial_zustand(request_meta(), location(), regular())
                .await
        })
        .await;
        assert!(first.is_err());
        assert_eq!(processes_under(&store, TX).await, 0);

        as_caller(async {
            handler(store.clone())
                .on_initial_zustand(request_meta(), location(), regular())
                .await
        })
        .await
        .expect("the retry is processed");
        assert_eq!(processes_under(&store, TX).await, 1);

        as_caller(async {
            handler(store.clone())
                .on_initial_zustand(request_meta(), location(), regular())
                .await
        })
        .await
        .expect("duplicate");
        assert_eq!(processes_under(&store, TX).await, 1);
    }

    #[tokio::test]
    async fn an_invalid_installation_date_leaves_the_order_id_available() {
        let store = store().await;
        let mut order = anmeldung();
        order.process_date = "2026-02-30".into();
        let result = as_caller(async {
            handler(store.clone())
                .on_anmeldung(request_meta(), order)
                .await
        })
        .await;
        assert!(matches!(
            result,
            Err(energy_api::Error::Http { status: 422, .. })
        ));
        assert_eq!(processes_under(&store, TX).await, 0);
        as_caller(async {
            handler(store.clone())
                .on_anmeldung(request_meta(), anmeldung())
                .await
        })
        .await
        .unwrap();
        assert_eq!(processes_under(&store, TX).await, 1);
    }

    #[tokio::test]
    async fn wim_anmeldung_is_processed_on_retry_after_a_failure() {
        let store = store().await;
        let first = as_caller(async {
            failing(&store)
                .on_anmeldung(request_meta(), anmeldung())
                .await
        })
        .await;
        assert!(first.is_err());
        assert_eq!(processes_under(&store, TX).await, 0);

        as_caller(async {
            handler(store.clone())
                .on_anmeldung(request_meta(), anmeldung())
                .await
        })
        .await
        .expect("the retry is processed");
        assert_eq!(processes_under(&store, TX).await, 1);

        as_caller(async {
            handler(store.clone())
                .on_anmeldung(request_meta(), anmeldung())
                .await
        })
        .await
        .expect("duplicate");
        assert_eq!(processes_under(&store, TX).await, 1);
    }

    #[tokio::test]
    async fn wim_binds_retries_to_the_frozen_order_and_indexes_concurrent_orders() {
        let store = store().await;
        let api = handler(store.clone());
        let original = request_meta();
        let retry = || wim_order::RequestMeta::new(Some(original.transaction_id));
        let melo = anmeldung().melo_id;
        as_caller(async {
            api.on_anmeldung(original, anmeldung()).await.unwrap();
            api.on_anmeldung(retry(), anmeldung()).await.unwrap();
            let mut date = anmeldung();
            date.process_date = "2026-10-02".into();
            let mut notes = anmeldung();
            notes.notes = Some("different access instructions".into());
            for changed in [date, notes] {
                assert!(matches!(
                    api.on_anmeldung(retry(), changed).await,
                    Err(energy_api::Error::Http { status: 409, .. })
                ));
            }
            assert_eq!(processes_under(&store, TX).await, 1);
            assert_eq!(processes_under(&store, &melo).await, 1);
            let next = wim_order::RequestMeta::new(None);
            api.on_anmeldung(next, anmeldung()).await.unwrap();
            assert_eq!(
                processes_under(&store, &next.transaction_id.to_string()).await,
                1
            );
            assert_eq!(processes_under(&store, &melo).await, 2);
        })
        .await;
    }

    #[tokio::test]
    async fn malo_ident_request_is_queued_on_retry_after_a_failure() {
        let store = store().await;
        let queued = |store: SlateDbStore| async move {
            store.pending_now(100).await.expect("outbox").len()
        };

        let api = handler(store.clone());
        let meta = request_meta();
        let retry = || malo_ident::RequestMeta::new(Some(meta.transaction_id));
        assert!(api.on_request(meta, None, identification()).await.is_err());
        as_caller(async {
            let other = "9900357000004".parse().unwrap();
            assert!(matches!(
                api.on_request(meta, Some(other), identification()).await,
                Err(energy_api::Error::Http { status: 403, .. })
            ));
            assert!(
                OUTBOX_FAULT
                    .scope(true, api.on_request(meta, None, identification()))
                    .await
                    .is_err()
            );
            assert_eq!(queued(store.clone()).await, 0);
            api.on_request(retry(), None, identification())
                .await
                .unwrap();
            api.on_request(retry(), Some(CALLER.parse().unwrap()), identification())
                .await
                .unwrap();
            let mut changed = identification();
            changed.identification_parameter_address.name = Some(Default::default());
            assert!(matches!(
                api.on_request(retry(), None, changed).await,
                Err(energy_api::Error::Http { status: 409, .. })
            ));
            let messages = store.pending_now(100).await.unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].payload["sender_market_partner_id"], CALLER);
            assert_eq!(messages[0].payload["tx_id"], TX);
        })
        .await;
    }
}
