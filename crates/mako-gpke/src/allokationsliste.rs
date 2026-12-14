//! GPKE Allokationsliste — LF requests allocation lists and billing basis data.
//!
//! This module handles LF-initiated requests for **Allokationslisten** and
//! **bilanzierte Menge** data as defined in the MMM (Mehr-/Mindermenge) process
//! family — the BDEW/VKU/bne/GEODE AWH „Prozesse Mehr-/Mindermengen Strom Gas"
//! V2.1, not a BNetzA Festlegung:
//!
//! | PID   | ⚡ | 🔥 | Direction | Description |
//! |-------|---|---|-----------|-------------|
//! | 17110 | — | ✅ | LF → NB   | Anforderung Allokationsliste (Gas-only; sent from here, received by `mako-gabi-gas` `gabi-gas-mmma`) |
//! | 17114 | ✅ | — | NB → ÜNB  | Anforderung der bilanzierten Menge (Strom-only) |
//! | 19110 | — | ✅ | NB → LF   | Ablehnung Allokationsliste (Gas-only; sent by `mako-gabi-gas` `gabi-gas-mmma`) |
//! | 19115 | ✅ | — | ÜNB → NB   | Ablehnung Anforderung bilanzierte Menge (Strom-only) |
//!
//! > **Note on 17110 / 19110**: These PIDs are Gas-only, the Gas twins of
//! > 17114/19115. This workflow is the LF's side — it sends the 17110 and
//! > receives the 19110. The inbound 17110 reaches the GNB, whose receiver is
//! > `mako-gabi-gas` `gabi-gas-mmma`.
//!
//! An April 13014 from ÜNB to NB names its 17114 in RFF+AGI. An NB-to-LF delivery
//! is independent. The October edition has no AGI for 13014 (MSCONS AHB 3.1g
//! and 3.2, ch. 10.3, p. 127). Gas 13013 is routed through `gabi-gas-mmma`.
//!
//! # Regulatory basis
//!
//! - **BDEW/VKU/bne/GEODE AWH „Prozesse Mehr-/Mindermengen Strom Gas" V2.1**
//!   (18.03.2025) — the MMM process family. There is no BNetzA Festlegung for
//!   it — BK6-22-024 covers GPKE Teil 4 and BK6-24-174 the rest, and neither
//!   mentions Allokationslisten.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::{
    error::WorkflowError,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID sets ──────────────────────────────────────────────────────────────────

/// Workflow name for the GPKE Allokationsliste / bilanzierte Menge process.
pub const WORKFLOW_NAME: &str = "gpke-allokationsliste";

/// The LF Gas registration of the MMM subscription receiver (ORDRSP AHB 1.1b ch. 4.2).
pub struct GasSupplierReplies;

impl mako_engine::builder::EngineModule for GasSupplierReplies {
    fn name(&self) -> &'static str {
        "gpke"
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        router.register(19_110, WORKFLOW_NAME);
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        vec![mako_engine::driver::WorkflowDriver::of::<
            GpkeAllokationslisteWorkflow,
        >(WORKFLOW_NAME)]
    }
}

/// ORDERS PIDs sent by LF (or other party) to NB requesting allocation data.
///
/// | PID   | ⚡ | 🔥 | Description |
/// |-------|---|---|-------------|
/// | 17110 | — | ✅ | Anforderung Allokationsliste (Gas-only; formally `gabi-gas-mmma`) |
/// | 17114 | ✅ | — | Anforderung der bilanzierten Menge (Strom-only) |
pub const ORDERS_ANFRAGE_PIDS: &[u32] = &[ORDERS_ANFRAGE_GAS_PID, 17114];

/// ORDERS 17110 — sent from here, received by the GNB's `gabi-gas-mmma`, so
/// `mako-gpke` does not route it.
pub const ORDERS_ANFRAGE_GAS_PID: u32 = 17110;

/// ORDRSP rejections of the Gas subscription or the April Strom order.
///
/// | PID   | ⚡ | 🔥 | Description |
/// |-------|---|---|-------------|
/// | 19110 | — | ✅ | Ablehnung Allokationsliste (Gas-only; formally `gabi-gas-mmma`) |
/// | 19115 | ✅ | — | Ablehnung Anforderung bilanzierte Menge (Strom-only) |
pub const ORDRSP_ABLEHNUNG_PIDS: &[u32] = &[19110, 19115];

/// Marktlokationsscharfe bilanzierte Menge Strom (MSCONS AHB 3.2, ch. 10.3, p. 127).
pub const MSCONS_RESPONSE_PIDS: &[u32] = &[13014];

// ── Domain events ─────────────────────────────────────────────────────────────

/// The two operations in ORDERS AHB 1.1b ch. 4.2, p. 23 (IMD DE 7081).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SubscriptionOperation {
    /// Start Abo (Z01).
    Start,
    /// Ende Abo (Z02).
    End,
}

/// The supplier's order for the monthly Gas list.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GasSubscription {
    /// Issuing LF.
    pub supplier: MarktpartnerCode,
    /// Number of the ORDERS in BGM DE 1004.
    pub document: String,
    /// First or last inclusive delivery month, CCYYMM.
    pub month: String,
    /// The operation requested of the GNB.
    pub operation: SubscriptionOperation,
}

/// A monthly list issued by the GNB. Redelivery preserves its business document and content.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeliveredList {
    /// MSCONS BGM DE 1004.
    pub document: String,
    /// Message content independent of the delivery reference.
    pub digest: String,
    /// The delivered list PID.
    pub pid: Pruefidentifikator,
}

/// Events emitted by the GPKE Allokationsliste workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AllokationslisteEvent {
    /// LF sent an ORDERS allocation-list request.
    AnforderungGesendet {
        /// ORDERS Prüfidentifikator (17114 for Strom; 17110 for Gas/shared).
        orders_pid: Pruefidentifikator,
        /// Netzbetreiber MP-ID.
        nb_mp_id: MarktpartnerCode,
        /// Affected MaLo (optional).
        malo: Option<MaLo>,
        /// The issued subscription; the Strom request has no subscription.
        subscription: Option<GasSubscription>,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// NB rejected the allocation-list request.
    AnforderungAbgelehnt {
        /// ORDRSP Prüfidentifikator (19115 for Strom; 19110 for Gas/shared).
        ordrsp_pid: Pruefidentifikator,
        /// Rejection reason.
        reason: Option<String>,
        /// Digest of the original ORDRSP business content.
        digest: String,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// Allocation list data delivered (via MSCONS).
    DatenGeliefert {
        /// The delivered list's business identity.
        list: DeliveredList,
        /// Message reference of the MSCONS.
        message_ref: MessageRef,
    },
}

impl EventPayload for AllokationslisteEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnforderungGesendet { .. } => "AllokationslisteAnforderungGesendet",
            Self::AnforderungAbgelehnt { .. } => "AllokationslisteAnforderungAbgelehnt",
            Self::DatenGeliefert { .. } => "AllokationslisteDatenGeliefert",
        }
    }

    fn antwort(&self) -> Option<mako_engine::envelope::Antwortcode> {
        match self {
            Self::AnforderungAbgelehnt {
                ordrsp_pid,
                reason: Some(code),
                ..
            } if ordrsp_pid.as_u32() == 19110 => Some(mako_engine::envelope::Antwortcode {
                code: code.clone(),
                codeliste: Some("G_0001".into()),
            }),
            _ => None,
        }
    }

    /// The original ORDERS and each addressed answer carry their own PID and transport reference.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnforderungGesendet {
                orders_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(orders_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AnforderungAbgelehnt {
                ordrsp_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(ordrsp_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::DatenGeliefert { list, message_ref } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(list.pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Data from the sent ORDERS.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnforderungData {
    /// ORDERS PID.
    pub orders_pid: Pruefidentifikator,
    /// Netzbetreiber MP-ID.
    pub nb_mp_id: MarktpartnerCode,
    /// Optional MaLo.
    pub malo: Option<MaLo>,
    /// The addressed Gas subscription.
    pub subscription: Option<GasSubscription>,
    /// Message reference.
    pub message_ref: MessageRef,
}

/// Current state of a GPKE Allokationsliste process.
///
/// ```text
/// New → AnforderungGesendet → DatenErhalten
///                          ↘ Abgelehnt
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum AllokationslisteState {
    /// No request sent yet.
    #[default]
    New,
    /// LF sent the request; awaiting MSCONS data or rejection.
    AnforderungGesendet(AnforderungData),
    /// NB rejected the request.
    Abgelehnt {
        /// Original request.
        anforderung: AnforderungData,
        /// Rejection ORDRSP PID.
        ordrsp_pid: Pruefidentifikator,
        /// Rejection reason.
        reason: Option<String>,
        /// Digest of the original ORDRSP business content.
        digest: String,
    },
    /// MSCONS 13014 reported independently of an ORDERS request.
    Einzelmeldung(DeliveredList),
    /// Data arrived via MSCONS.
    DatenErhalten {
        /// The monthly MSCONS already recorded, keyed by their BGM numbers.
        documents: std::collections::BTreeMap<String, String>,
        /// Original request.
        anforderung: AnforderungData,
    },
}

impl AllokationslisteState {
    /// Stable label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Einzelmeldung(_) => "Einzelmeldung",
            Self::AnforderungGesendet(_) => "AnforderungGesendet",
            Self::Abgelehnt { .. } => "Abgelehnt",
            Self::DatenErhalten { .. } => "DatenErhalten",
        }
    }

    /// Whether terminal.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        match self {
            Self::Abgelehnt { .. } | Self::Einzelmeldung(_) => true,
            Self::AnforderungGesendet(original) => original
                .subscription
                .as_ref()
                .is_some_and(|s| s.operation == SubscriptionOperation::End),
            Self::DatenErhalten { anforderung, .. } => {
                anforderung.orders_pid.as_u32() != ORDERS_ANFRAGE_GAS_PID
            }
            Self::New => false,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Allokationsliste workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum AllokationslisteCommand {
    /// LF requests an allocation list or billing-basis data.
    SendAnforderung {
        /// ORDERS PID (17114 for Strom; 17110 for Gas/shared).
        orders_pid: Pruefidentifikator,
        /// Netzbetreiber MP-ID.
        nb_mp_id: MarktpartnerCode,
        /// Affected MaLo (optional).
        malo: Option<MaLo>,
        /// Message reference.
        message_ref: MessageRef,
        /// ORDERS body payload.
        payload: serde_json::Value,
    },
    /// NB rejected the request.
    ReceiveAblehnung {
        /// ORDRSP PID (19115 for Strom; 19110 for Gas/shared).
        ordrsp_pid: Pruefidentifikator,
        /// Rejection reason.
        reason: Option<String>,
        /// Digest of the original ORDRSP business content.
        digest: String,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// MSCONS data delivered (positive response).
    NotifyDatenGeliefert {
        /// The delivered list.
        list: DeliveredList,
        /// Message reference.
        message_ref: MessageRef,
    },
}

impl CommandPayload for AllokationslisteCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Allokationsliste workflow — LF requests allocation and billing-basis data.
///
/// The workflow registers no Frist. The MMM AWH V2.1 answers the Gas
/// Abonnement (17110) „unverzüglich", which counts nothing, and its 1-WT
/// window on the Strom Bestellung der bilanzierten Menge (17114, Kap. 4.1.2.3
/// Nr. 2) has no application from 01.10.2026 (Kap. 4.1.2.2 „Weitere
/// Anforderungen").
pub struct GpkeAllokationslisteWorkflow;

impl Workflow for GpkeAllokationslisteWorkflow {
    type State = AllokationslisteState;
    type Event = AllokationslisteEvent;
    type Command = AllokationslisteCommand;

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            AllokationslisteEvent::AnforderungGesendet {
                orders_pid,
                nb_mp_id,
                malo,
                message_ref,
                subscription,
            } => AllokationslisteState::AnforderungGesendet(AnforderungData {
                orders_pid: *orders_pid,
                nb_mp_id: nb_mp_id.clone(),
                malo: malo.clone(),
                message_ref: message_ref.clone(),
                subscription: subscription.clone(),
            }),
            AllokationslisteEvent::AnforderungAbgelehnt {
                ordrsp_pid,
                reason,
                digest,
                ..
            } => match state {
                AllokationslisteState::AnforderungGesendet(anforderung) => {
                    AllokationslisteState::Abgelehnt {
                        anforderung,
                        ordrsp_pid: *ordrsp_pid,
                        reason: reason.clone(),
                        digest: digest.clone(),
                    }
                }
                other => other,
            },
            AllokationslisteEvent::DatenGeliefert { list, .. } => {
                let (anforderung, mut documents) = match state {
                    AllokationslisteState::New if list.pid.as_u32() == 13014 => {
                        return AllokationslisteState::Einzelmeldung(list.clone());
                    }
                    AllokationslisteState::AnforderungGesendet(original) => {
                        (original, std::collections::BTreeMap::new())
                    }
                    AllokationslisteState::DatenErhalten {
                        anforderung,
                        documents,
                    } => (anforderung, documents),
                    other => return other,
                };
                documents.insert(list.document.clone(), list.digest.clone());
                AllokationslisteState::DatenErhalten {
                    anforderung,
                    documents,
                }
            }
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            AllokationslisteCommand::SendAnforderung {
                orders_pid,
                nb_mp_id,
                malo,
                message_ref,
                payload,
            } => {
                if !matches!(state, AllokationslisteState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !ORDERS_ANFRAGE_PIDS.contains(&orders_pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "not a valid Allokationsliste ORDERS PID: {orders_pid}",
                    )));
                }
                // The column's own fields come in `payload`, laid over the
                // head at the top, where the renderer reads them.
                let body = crate::outbound::mit_spalte(
                    &mako_engine::payload::OrdersPayload {
                        pid: Some(orders_pid.as_u32()),
                        location: malo.as_ref().map(|m| m.as_str().to_owned()),
                        message_ref: Some(message_ref.as_str().to_owned()),
                        ..Default::default()
                    },
                    &payload,
                )?;
                let subscription = if orders_pid.as_u32() == ORDERS_ANFRAGE_GAS_PID {
                    let facts = body
                        .sender
                        .as_deref()
                        .zip(body.document_id.as_ref())
                        .zip(body.zeitintervall.as_ref());
                    let Some(((lf, number), month)) = facts else {
                        return Err(WorkflowError::rejected(
                            "a Gas subscription requires its supplier, BGM number and delivery month",
                        ));
                    };
                    if body.location.is_some() {
                        return Err(WorkflowError::rejected(
                            "the Gas subscription covers all of the supplier's MaLos",
                        ));
                    }
                    let operation = match body.abonnement.as_deref() {
                        Some("Z01") => SubscriptionOperation::Start,
                        Some("Z02") => SubscriptionOperation::End,
                        _ => {
                            return Err(WorkflowError::rejected(
                                "a Gas subscription requires IMD Z01 or Z02",
                            ));
                        }
                    };
                    Some(GasSubscription {
                        operation,
                        supplier: MarktpartnerCode::new(lf),
                        document: number.clone(),
                        month: month.clone(),
                    })
                } else {
                    None
                };
                let event = AllokationslisteEvent::AnforderungGesendet {
                    orders_pid,
                    subscription,
                    nb_mp_id: nb_mp_id.clone(),
                    malo: malo.clone(),
                    message_ref: message_ref.clone(),
                };
                let outbox = vec![PendingOutbox::typed(nb_mp_id.as_str(), &body)];
                Ok(WorkflowOutput::with_outbox(vec![event], outbox))
            }

            AllokationslisteCommand::ReceiveAblehnung {
                ordrsp_pid,
                reason,
                digest,
                message_ref,
            } => {
                if let AllokationslisteState::Abgelehnt { digest: held, .. } = state {
                    if held == &digest {
                        return Ok(WorkflowOutput::events(Vec::new()));
                    }
                    return Err(WorkflowError::rejected(
                        "the subscription already has a different rejection",
                    ));
                }
                let AllokationslisteState::AnforderungGesendet(original) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AnforderungGesendet",
                        state.label(),
                    ));
                };
                if state.is_terminal() {
                    return Err(WorkflowError::rejected(
                        "an Ende Abo takes no rejection (ORDRSP AHB 1.1b ch. 4.2 p. 15)",
                    ));
                }
                if !matches!(
                    (original.orders_pid.as_u32(), ordrsp_pid.as_u32()),
                    (17110, 19110) | (17114, 19115)
                ) {
                    return Err(WorkflowError::rejected(format!(
                        "not a valid Allokationsliste rejection ORDRSP PID: {ordrsp_pid}",
                    )));
                }
                Ok(vec![AllokationslisteEvent::AnforderungAbgelehnt {
                    ordrsp_pid,
                    reason,
                    digest,
                    message_ref,
                }]
                .into())
            }

            AllokationslisteCommand::NotifyDatenGeliefert { list, message_ref } => {
                let original = match state {
                    AllokationslisteState::New if list.pid.as_u32() == 13014 => {
                        return Ok(vec![AllokationslisteEvent::DatenGeliefert {
                            list,
                            message_ref,
                        }]
                        .into());
                    }
                    AllokationslisteState::Einzelmeldung(recorded) => {
                        if recorded.document == list.document && recorded.digest == list.digest {
                            return Ok(WorkflowOutput::events(Vec::new()));
                        }
                        return Err(WorkflowError::rejected(
                            "the same MSCONS document has different content",
                        ));
                    }
                    AllokationslisteState::AnforderungGesendet(original) => original,
                    AllokationslisteState::DatenErhalten {
                        anforderung,
                        documents,
                    } => {
                        if let Some(recorded) = documents.get(&list.document) {
                            if *recorded == list.digest {
                                return Ok(WorkflowOutput::events(Vec::new()));
                            }
                            return Err(WorkflowError::rejected(
                                "the same MSCONS document has different content",
                            ));
                        }
                        if anforderung.orders_pid.as_u32() != ORDERS_ANFRAGE_GAS_PID {
                            return Ok(WorkflowOutput::events(Vec::new()));
                        }
                        anforderung
                    }
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "issued or active subscription",
                            state.label(),
                        ));
                    }
                };
                if original
                    .subscription
                    .as_ref()
                    .is_some_and(|s| s.operation == SubscriptionOperation::End)
                {
                    return Err(WorkflowError::rejected(
                        "a monthly list must name the order that started the subscription",
                    ));
                }
                if !matches!(
                    (original.orders_pid.as_u32(), list.pid.as_u32()),
                    (17110, 13013) | (17114, 13014)
                ) {
                    return Err(WorkflowError::rejected(
                        "the MSCONS PID does not answer this ORDERS",
                    ));
                }
                Ok(vec![AllokationslisteEvent::DatenGeliefert { list, message_ref }].into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(code: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(code).expect("valid PID")
    }

    #[test]
    fn verlauf_states_orders_out_and_ordrsp_and_mscons_in() {
        let gesendet = AllokationslisteEvent::AnforderungGesendet {
            orders_pid: pid(17_114),
            nb_mp_id: MarktpartnerCode::new("9900357000004"),
            malo: None,
            subscription: None,
            message_ref: MessageRef::new("ORD-1"),
        };
        assert_eq!(
            gesendet.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(17_114),
                message_ref: Some("ORD-1".to_owned()),
            })
        );
        let abgelehnt = AllokationslisteEvent::AnforderungAbgelehnt {
            ordrsp_pid: pid(19_115),
            reason: None,
            digest: "rejection".into(),
            message_ref: MessageRef::new("RSP-1"),
        };
        assert_eq!(
            abgelehnt.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(19_115),
                message_ref: Some("RSP-1".to_owned()),
            })
        );
        let geliefert = AllokationslisteEvent::DatenGeliefert {
            list: DeliveredList {
                document: "MSCONS1".into(),
                digest: "digest".into(),
                pid: pid(13014),
            },
            message_ref: MessageRef::new("MSC-1"),
        };
        assert_eq!(
            geliefert.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(13014),
                message_ref: Some("MSC-1".to_owned()),
            })
        );
    }
}
