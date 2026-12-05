//! Receipt and decision of an addressed 44022 on the original supplier request.

use crate::{
    lf_anmeldung::{GasDocument, request_category},
    lieferbeginn::{GasSupplierChangeEvent as Event, GasSupplierChangeState as State},
    stornierung::{StornoAblehnung, withdrawal_reply},
};
use mako_engine::{
    error::WorkflowError,
    outbox::PendingOutbox,
    types::{MarktpartnerCode, MessageRef},
    workflow::WorkflowOutput,
};

/// A cancellation document and the addressed original IDE (UTILMD Gas AHB 1.2 ch. 5.2, pp. 25–28).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Withdrawal {
    /// BGM and IDE of the 44022.
    pub document: GasDocument,
    /// Original IDE named in its SG6 RFF+ACW.
    pub original: String,
    /// BGM DE 1001 of both documents.
    pub category: String,
    /// MP-ID of the original requester.
    pub sender: MarktpartnerCode,
    /// MP-ID of the original recipient.
    pub receiver: MarktpartnerCode,
}

/// The recipient’s decision on a specific withdrawal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Decision {
    /// Accept with 44023.
    Confirm,
    /// Refuse with 44024 and its G_0003 reason.
    Refuse(StornoAblehnung),
}

/// The receipt stays on the original after the operator decides it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WithdrawalCase {
    /// Verified incoming document.
    pub request: Withdrawal,
    /// The recorded answer, once decided.
    pub decision: Option<Decision>,
}

pub(crate) fn receive(
    state: &State,
    request: Withdrawal,
    message_ref: MessageRef,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let data = state.data().ok_or_else(|| {
        WorkflowError::rejected("the original Gas request has no addressable evidence")
    })?;
    if data.vorgang.vorgangsnummer.as_deref() != Some(&request.original)
        || data.sender != request.sender
        || data.receiver != request.receiver
        || request_category(data.pruefidentifikator.as_u32()) != Some(request.category.as_str())
    {
        return Err(WorkflowError::rejected(
            "the withdrawal does not identify this original request",
        ));
    }
    if let Some(case) = data
        .withdrawals
        .iter()
        .find(|c| c.request.document.transaction == request.document.transaction)
    {
        return if case.request == request {
            Ok(WorkflowOutput::events(vec![]))
        } else {
            Err(WorkflowError::rejected(
                "the same withdrawal IDE carries a different document",
            ))
        };
    }
    if data
        .withdrawals
        .last()
        .is_some_and(|c| c.decision.is_none())
    {
        return Err(WorkflowError::rejected(
            "the original already awaits a withdrawal decision",
        ));
    }
    let automatic = match state {
        State::ValidationPassed(_) => None,
        State::AntwortGesendet { .. }
        | State::Active(_)
        | State::Completed(_)
        | State::Rejected {
            answered: Some(_), ..
        } => Some(StornoAblehnung::SchonBeantwortet),
        State::Withdrawn(_) => Some(StornoAblehnung::Doppelmeldung),
        _ => {
            return Err(WorkflowError::rejected(
                "no original business decision can be established",
            ));
        }
    };
    if let Some(reason) = automatic {
        let reply = withdrawal_reply(
            &request.sender,
            &request.receiver,
            &request.category,
            &request.document.transaction,
            Some(&reason),
        );
        return Ok(WorkflowOutput::with_outbox(
            vec![
                Event::WithdrawalReceived {
                    request,
                    message_ref,
                },
                Event::WithdrawalDecided {
                    decision: Decision::Refuse(reason),
                },
            ],
            vec![reply],
        ));
    }
    Ok(WorkflowOutput::events(vec![Event::WithdrawalReceived {
        request,
        message_ref,
    }]))
}

pub(crate) fn decide(
    state: &State,
    transaction: &str,
    decision: Decision,
) -> Result<WorkflowOutput<Event>, WorkflowError> {
    let data = state
        .data()
        .ok_or_else(|| WorkflowError::rejected("no original supplier request"))?;
    let case = data
        .withdrawals
        .iter()
        .find(|case| case.request.document.transaction == transaction)
        .ok_or_else(|| WorkflowError::rejected("no such withdrawal on this original"))?;
    if let Some(recorded) = &case.decision {
        return if recorded == &decision {
            Ok(WorkflowOutput::events(vec![]))
        } else {
            Err(WorkflowError::rejected(
                "the withdrawal has a different decision",
            ))
        };
    }
    if !matches!(state, State::ValidationPassed(_)) {
        return Err(WorkflowError::rejected(
            "the original request is no longer unanswered",
        ));
    }
    let request = &case.request;
    let refusal = match &decision {
        Decision::Confirm => None,
        Decision::Refuse(reason) => {
            reason.validate()?;
            if *reason == StornoAblehnung::SchonBeantwortet {
                return Err(WorkflowError::rejected(
                    "the original request has no business answer",
                ));
            }
            Some(reason)
        }
    };
    let mut outbox = vec![withdrawal_reply(
        &request.sender,
        &request.receiver,
        &request.category,
        transaction,
        refusal,
    )];
    if decision == Decision::Confirm {
        let mut completed = serde_json::json!({"pid":44023,"malo_id":data.malo_id.as_str(),
            "process_date":data.process_date,"accepted":true,"outcome":"cancelled",
            "antwortcode":"E15","codeliste":"G_0004"});
        if data.pruefidentifikator.as_u32() == 44_001 {
            completed["new_supplier"] = data.sender.as_str().into();
        }
        outbox.push(PendingOutbox::new("ProcessCompleted", "", completed));
    }
    Ok(WorkflowOutput::with_outbox(
        vec![Event::WithdrawalDecided { decision }],
        outbox,
    ))
}
