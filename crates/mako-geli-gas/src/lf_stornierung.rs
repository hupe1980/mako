//! Supplier cancellation of an unanswered request (UTILMD AHB Gas 1.2 ch. 5.2, pp. 25–28).

use crate::lf_anmeldung::{
    GasDocument, GeliGasLfAnmeldungEvent as Event, GeliGasLfAnmeldungState as State,
    request_category,
};
use mako_engine::{
    error::WorkflowError,
    outbox::PendingOutbox,
    payload::UtilmdPayload,
    types::{MessageRef, Pruefidentifikator},
    workflow::WorkflowOutput,
};

/// Cancellation answers routed to the original supplier request.
pub const ANTWORT_PIDS_LF: &[u32] = &[44_023, 44_024];

/// The cancellation and any answer to its IDE.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Cancellation {
    /// Original 44022 BGM and IDE.
    pub document: GasDocument,
    /// Business answer retained across transport redelivery.
    pub answer: Option<CancellationAnswer>,
}

/// The respondent's decision on a specific 44022.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CancellationAnswer {
    /// Response BGM and IDE.
    pub document: GasDocument,
    /// Cancellation IDE in SG6 RFF+TN.
    pub reference: String,
    /// 44023 confirmation or 44024 refusal.
    pub pid: Pruefidentifikator,
    /// SG4 STS+E01 decision.
    pub code: String,
    /// Additional information from SG4 FTX+ACB.
    pub detail: Option<String>,
}

pub(crate) fn request(
    state: &State,
    document: GasDocument,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let State::Pending(data) = state else {
        return Err(WorkflowError::rejected(
            "the original request has already been answered",
        ));
    };
    if data
        .cancellation
        .as_ref()
        .is_some_and(|c| c.answer.is_none())
    {
        return Err(WorkflowError::rejected(
            "the original request already awaits a cancellation answer",
        ));
    }
    let category = request_category(data.pruefidentifikator.as_u32())
        .ok_or_else(|| WorkflowError::rejected("unknown category of cancelled Gas request"))?;
    let outbox = PendingOutbox::typed(
        data.receiver.as_str(),
        &UtilmdPayload {
            pid: 44_022,
            sender: data.sender.as_str().into(),
            receiver: Some(data.receiver.as_str().into()),
            document_number: Some(document.number.clone()),
            vorgangsnummer: Some(document.transaction.clone()),
            cancelled_transaction: Some(data.document.transaction.clone()),
            transaktionsgrund: Some("E05".into()),
            document_code: Some(category.into()),
            ..Default::default()
        },
    );
    let event = Event::CancellationRequested {
        document,
        original: data.document.clone(),
        original_pid: data.pruefidentifikator,
        sender: data.sender.clone(),
        receiver: data.receiver.clone(),
    };
    Ok(WorkflowOutput::with_outbox(vec![event], vec![outbox]))
}

pub(crate) fn answer(
    state: &State,
    reply: CancellationAnswer,
    message_ref: MessageRef,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let active = state
        .data()
        .and_then(|d| d.cancellation.as_ref())
        .filter(|c| c.document.transaction == reply.reference)
        .ok_or_else(|| {
            WorkflowError::rejected("the answer does not address the outstanding cancellation")
        })?;
    if let Some(recorded) = &active.answer {
        return if recorded == &reply {
            Ok(WorkflowOutput::events(vec![]))
        } else {
            Err(WorkflowError::rejected(
                "the cancellation has a different recorded answer",
            ))
        };
    }
    match (reply.pid.as_u32(), reply.code.as_str()) {
        (44_023, "E15") if matches!(state, State::Pending(_)) => {}
        (44_024, "Z14" | "ZE1") => {}
        (44_024, "E14")
            if reply
                .detail
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()) => {}
        _ => {
            return Err(WorkflowError::rejected(
                "the cancellation decision conflicts with the original request or answer column",
            ));
        }
    }
    let mut outbox = Vec::new();
    if reply.pid.as_u32() == 44_023 {
        let data = state
            .data()
            .expect("the answer addresses the original request");
        let mut completed = serde_json::json!({
            "pid": 44_023, "malo_id": data.malo_id.as_str(), "process_date": data.process_date,
            "accepted": true, "outcome": "cancelled", "antwortcode": reply.code, "codeliste": "G_0004"
        });
        if data.pruefidentifikator.as_u32() == 44_001 {
            completed["new_supplier"] = data.sender.as_str().into();
        }
        outbox.push(PendingOutbox::new("ProcessCompleted", "", completed));
    }
    Ok(WorkflowOutput::with_outbox(
        vec![Event::CancellationAnswered { reply, message_ref }],
        outbox,
    ))
}
