//! Closed records at the engine outbox to CloudEvents boundary.

use mako_engine::erp::ErpEventType;
use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WireMessage<D> {
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    check_id: Option<u32>,
    direction: D,
    from: String,
    to: String,
    reference: String,
    #[schemars(regex(pattern = "^[a-f0-9]{64}$"))]
    archive_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    market_location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    delivery_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    delivery_end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    process: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Sent {
    Sent,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Received {
    Received,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct MessageSent(WireMessage<Sent>);
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct MessageReceived(WireMessage<Received>);

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AperakNotice {
    message_ref: String,
    bezug_message_ref: Option<String>,
    error_code: Option<String>,
    sender: String,
    receiver: Option<String>,
    process_resolved: bool,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct AperakAccepted(AperakNotice);

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
struct AperakRejected(AperakNotice);

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContrlReceived {
    message_ref: String,
    interchange_ref: Option<String>,
    accepted: bool,
    action_code: Option<String>,
    sender: String,
    receiver: Option<String>,
    process_resolved: bool,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GasDay {
    #[schemars(extend("format" = "date"))]
    date: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AllocationMissing {
    gas_day: GasDay,
    sender_eic: String,
    receiver_eic: String,
    pruefidentifikator: u32,
    deadline_label: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NominationCurtailed {
    gas_day: GasDay,
    sender_eic: String,
    receiver_eic: String,
    pruefidentifikator: u32,
    nomination_ref: String,
    nominated_kwh: Option<String>,
    confirmed_kwh: Option<String>,
    curtailed_kwh: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NominationRejected {
    gas_day: GasDay,
    sender_eic: String,
    receiver_eic: String,
    pruefidentifikator: u32,
    nomination_ref: String,
    reason: String,
    nominated_kwh: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NomresMissing {
    gas_day: GasDay,
    sender_eic: String,
    receiver_eic: String,
    pruefidentifikator: u32,
    nomination_ref: String,
    deadline_label: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DispatchConfirmed {
    tx_id: String,
    location_id: String,
    location_type: String,
    execution_time_from: String,
    execution_time_until: Option<String>,
    max_power_kw: Option<String>,
    command_type: String,
    sender_mp_id: String,
    produkt_code: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaloIdentified {
    tx_id: String,
    malo_id: String,
    nb_mp_id: String,
    sender_market_partner_id: String,
    tenant_id: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SupplierAnswer {
    #[serde(rename = "type")]
    kind: String,
    pid: u32,
    malo_id: String,
    grid_operator: String,
    lfa_mp_id: String,
    anmeldung_process_id: String,
    zustimmung: bool,
    fristablauf: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grund: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zuordnungsende: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeadLetterRecorded {
    #[schemars(extend("format" = "uuid"))]
    dead_letter_id: String,
    reason: String,
    detail: String,
    rejected_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "uuid"))]
    undelivered_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receiver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_name: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProcessFailed {
    reason: String,
    #[schemars(extend("format" = "uuid"))]
    undelivered_message_id: String,
    undelivered_message_type: String,
    recipient: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum DeadlineElapsed {
    Market {
        deadline_label: String,
        #[schemars(extend("format" = "uuid"))]
        deadline_id: String,
        #[schemars(extend("format" = "date-time"))]
        due_at: Option<String>,
    },
    Electricity {
        deadline_label: String,
        #[schemars(extend("format" = "uuid"))]
        deadline_id: String,
        pid: u32,
        malo: String,
        new_supplier: String,
        grid_operator: String,
    },
    Gas {
        deadline_label: String,
        #[schemars(extend("format" = "uuid"))]
        deadline_id: String,
        pid: u32,
        variant: String,
        malo_id: String,
        sender: String,
        receiver: String,
    },
}

fn bind<P: EventPayload + serde::de::DeserializeOwned>(
    data: &mut Value,
) -> Result<Option<String>, serde_json::Error> {
    let record = serde_json::from_value::<P>(data.take())?;
    *data = serde_json::to_value(record)?;
    Ok(Some(mako_service::cloudevent::schema_url(P::TYPE)))
}

// Each match arm binds one semantic outbox outcome to its native wire schema.
macro_rules! contracts {
    ($($kind:pat => $record:ty => $wire:path),+ $(,)?) => {
        $(impl EventPayload for $record { const TYPE: &'static str = $wire; })+

        pub(super) fn bind_native(kind: &ErpEventType, data: &mut Value) -> Result<Option<String>, serde_json::Error> {
            match kind {
                $($kind => bind::<$record>(data),)+
                _ => Ok(None),
            }
        }

        #[cfg(test)]
        pub(super) fn schemas() -> Vec<(&'static str, Value)> {
            vec![$(mako_service::cloudevent::event_schema::<$record>()),+]
        }
    };
}

contracts! {
    ErpEventType::MessageSent => MessageSent => mako_events::mako::MESSAGE_SENT,
    ErpEventType::MessageReceived => MessageReceived => mako_events::mako::MESSAGE_RECEIVED,
    ErpEventType::ProcessInitiated => super::lifecycle::ProcessInitiated => mako_events::mako::PROCESS_INITIATED,
    ErpEventType::ProcessAnswered => super::lifecycle::ProcessAnswered => mako_events::mako::PROCESS_ANSWERED,
    ErpEventType::ProcessCompleted => super::lifecycle::ProcessCompleted => mako_events::mako::PROCESS_COMPLETED,
    ErpEventType::AperakAccepted => AperakAccepted => mako_events::mako::APERAK_ACCEPTED,
    ErpEventType::AperakRejected { .. } => AperakRejected => mako_events::mako::APERAK_REJECTED,
    ErpEventType::ContrlReceived => ContrlReceived => mako_events::mako::CONTRL_RECEIVED,
    ErpEventType::GabiFinalAllocationOverdue => AllocationMissing => mako_events::gabi::ALOCAT_MISSING,
    ErpEventType::GabiNominationCurtailed => NominationCurtailed => mako_events::gabi::NOMINATION_CURTAILED,
    ErpEventType::GabiNominationRejected => NominationRejected => mako_events::gabi::NOMINATION_REJECTED,
    ErpEventType::GabiNomresMissing => NomresMissing => mako_events::gabi::NOMRES_MISSING,
    ErpEventType::VppDispatchConfirmed => DispatchConfirmed => mako_events::vpp::DISPATCH_CONFIRMED,
    ErpEventType::MaloIdentified => MaloIdentified => mako_events::mako::MALO_IDENTIFIED,
    ErpEventType::AbmeldeanfrageBeantwortet => SupplierAnswer => mako_events::mako::ABMELDEANFRAGE_BEANTWORTET,
    ErpEventType::DeadLetterRecorded => DeadLetterRecorded => mako_events::mako::DEAD_LETTER_RECORDED,
    ErpEventType::ProcessFailed { .. } => ProcessFailed => mako_events::mako::PROCESS_FAILED,
    ErpEventType::AntwortfristAbgelaufen => DeadlineElapsed => mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
}
