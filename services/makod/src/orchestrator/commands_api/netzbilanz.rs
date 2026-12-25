//! netzbilanzd NNE/MMM invoice generation (NB role, outbound INVOIC).
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;

// ── netzbilanzd NNE/MMM invoice generation (NB role, outbound INVOIC) ─────────

/// Read a party MP-ID, preferring the role-neutral name over the legacy one.
fn party(payload: &serde_json::Value, preferred: &str, legacy: &str) -> String {
    payload
        .get(preferred)
        .or_else(|| payload.get(legacy))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Issue an NB invoice: `invoic.nne-abschlag.stellen` (PID 31001),
/// `invoic.nne.stellen` (31002, NN-Rechnung Strom and Gas — the Sparte is
/// carried in the `rechnung`, not the PID) and `invoic.mmm.stellen` (31005).
///
/// Builds the INVOIC from the payload's `rechnung` and spawns the
/// `gpke-abrechnung` process in the invoicer role, keyed by `invoice_ref` —
/// which `netzbilanzd` sets to the `rechnungsnummer` — so the Lieferant's
/// REMADV correlates back to it ([`super::invoic_stellen`]).
pub(super) async fn dispatch_nne_send_invoic(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid: u32,
) -> Result<DispatchOutcome, DispatchError> {
    // `sender_mp_id` / `recipient_mp_id` are what the settlement resolved and
    // what `netzbilanzd` stores; `nb_mp_id` / `lf_mp_id` are the older names and
    // stay accepted. Reading only the old pair left both parties empty, and an
    // INVOIC with no sender and no recipient is not a message anyone can route.
    let nb_mp_id = party(payload, "sender_mp_id", "nb_mp_id");
    let lf_mp_id = party(payload, "recipient_mp_id", "lf_mp_id");
    super::e_rechnung::edi_pruefen(state.marktd_client.as_deref(), payload, &lf_mp_id).await?;
    super::invoic_stellen::invoic_stellen::<GpkeAbrechnungWorkflow>(
        state,
        payload,
        super::invoic_stellen::Ausstellung {
            workflow_name: "gpke-abrechnung",
            pid,
            sender: &nb_mp_id,
            recipient: &lf_mp_id,
        },
    )
    .await
}

pub(super) fn cmd_invoic_nne_abschlag_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_nne_send_invoic(s, p, 31001))
}

pub(super) fn cmd_invoic_nne_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_nne_send_invoic(s, p, 31002))
}

pub(super) fn cmd_invoic_mmm_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    // The Mindermenge is the 31005, the Mehrmenge the NB's selbst ausgestellte
    // 31006 (INVOIC AHB 1.0b Kap. 3, S. 5) — which one the Rechnung says.
    let selbst = p
        .get("rechnung")
        .and_then(|r| r.get("netznutzungrechnungsart"))
        .and_then(|v| v.as_str())
        == Some("SELBSTAUSGESTELLT");
    Box::pin(dispatch_nne_send_invoic(
        s,
        p,
        if selbst { 31006 } else { 31005 },
    ))
}

/// Issue the WiM MSB-Rechnung (PID 31009) through the **dedicated** WiM billing
/// workflow ([`WimInvoicWorkflow`]) — not `GpkeAbrechnungWorkflow`, which
/// rejects 31009 (its `GPKE_INVOIC_PIDS` are GPKE-only). Spawns the WiM process
/// in the MSB invoicer role so the payer's inbound REMADV (33001–33004)
/// correlates back to it ([`super::invoic_stellen`]).
async fn dispatch_wim_msb_send_invoic(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let party = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| DispatchError::InvalidPayload(format!("missing {key}")))
    };
    let sender = party("sender_mp_id")?;
    let recipient = party("recipient_mp_id")?;
    if state.parties.ahb_rolle(sender) != Some("MSB")
        || state.parties.sparte_of(sender) != Some(crate::party_registry::RoleSparte::Strom)
    {
        return Err(DispatchError::InvalidPayload(
            "sender_mp_id must identify a configured Strom MSB".into(),
        ));
    }
    super::e_rechnung::edi_pruefen(state.marktd_client.as_deref(), payload, recipient).await?;
    super::invoic_stellen::invoic_stellen::<WimInvoicWorkflow>(
        state,
        payload,
        super::invoic_stellen::Ausstellung {
            workflow_name: mako_wim::invoic::WORKFLOW_NAME,
            pid: 31009,
            sender,
            recipient,
        },
    )
    .await
}

/// WiM MSB-Rechnung dispatch (PID 31009 outbound). See [`dispatch_wim_msb_send_invoic`].
pub(super) fn cmd_wim_msb_rechnung_stellen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_wim_msb_send_invoic(s, p))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CorrectnessRequest {
    #[serde(default, deserialize_with = "super::present_selector")]
    process_id: Option<mako_engine::ids::ProcessId>,
    invoice_ref: String,
    reason: String,
    contact: String,
    contact_comm: String,
}

pub(super) fn cmd_wim_correctness_notice<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        let request: CorrectnessRequest = serde_json::from_value(payload.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let key = crate::ingest_dispatcher::rechnungssteller_key(&request.invoice_ref);
        let identity = find_correlated_identity(
            state,
            &key,
            mako_wim::invoic::WORKFLOW_NAME,
            request.process_id,
        )
        .await?;
        dispatch_to_identity_in_version::<WimInvoicWorkflow, _>(
            state,
            identity,
            &[],
            |current, version| {
                let mako_invoic::InvoicState::PaymentDisputed {
                    data,
                    comdis_due: Some(_),
                    ..
                } = current
                else {
                    return Err(DispatchError::Engine(
                        mako_engine::error::WorkflowError::invalid_state(
                            "PaymentDisputed with an open COMDIS window",
                            current.label(),
                        )
                        .into(),
                    ));
                };
                if answering_strom_msb(state)? != data.sender.as_str() {
                    return Err(DispatchError::InvalidPayload(
                        "the invoice issuer is not the addressed MSB".into(),
                    ));
                }
                let profile_date = version.date().ok_or_else(|| {
                    DispatchError::InvalidPayload("the invoice has no format date".into())
                })?;
                let sent_at = time::OffsetDateTime::now_utc();
                let message_ref = crate::orchestrator::edifact_renderer::msg_ref_from_uuid(
                    &uuid::Uuid::new_v4().to_string(),
                );
                let notice =
                    correctness_message(data, &request, profile_date, sent_at, &message_ref)?;
                Ok(InvoicCommand::SendCorrectnessNotice { notice, sent_at })
            },
        )
        .await
    })
}

fn correctness_message(
    data: &mako_invoic::InvoicData,
    request: &CorrectnessRequest,
    profile_date: time::Date,
    sent_at: time::OffsetDateTime,
    message_ref: &str,
) -> Result<edi_energy::builders::ValidatedInvoiceCorrectness, DispatchError> {
    use edi_energy::{MessageType, ReleaseRegistry, ReleaseTrack, builders};
    let terms = data
        .issued_wim
        .as_ref()
        .ok_or_else(|| DispatchError::InvalidPayload("missing original invoice terms".into()))?;
    let (role, tree) = terms.correctness_tree().ok_or_else(|| {
        DispatchError::InvalidPayload("no WiM correctness notice for this invoice".into())
    })?;
    let profile = ReleaseRegistry::global()
        .profile_for_date_and_track(MessageType::Comdis, profile_date, ReleaseTrack::Short)
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("no COMDIS profile for {profile_date}"))
        })?;
    builders::ComdisBuilder::new(profile.release().clone())
        .sender(data.sender.as_str())
        .receiver(data.recipient.as_str())
        .message_ref(message_ref)
        .document_id(message_ref)
        .document_date(crate::orchestrator::invoic_ausgang::dtm303(sent_at))
        .invoice_correctness(
            &builders::InvoiceCorrectness {
                invoice_ref: data.invoice_ref.as_str(),
                amount_due: &terms.amount_due.normalize().to_string(),
                ebd: tree,
                reason: request.reason.trim(),
                contact: request.contact.trim(),
                contact_comm: request.contact_comm.trim(),
            },
            profile,
            role,
        )
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_engine::types::{MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_invoic::{InvoicData, WimInvoiceTerms, WimPayer};
    use time::macros::{date, datetime};

    #[test]
    fn esa_correctness_notice_validates_its_tree_and_escapes_the_explanation() {
        let data = InvoicData {
            second_answer_due: None,
            second_answered: false,
            pruefidentifikator: Pruefidentifikator::new(31009).unwrap(),
            sender: MarktpartnerCode::new("9900357000004"),
            recipient: MarktpartnerCode::new("9900012345678"),
            document_date: "20261101".into(),
            invoice_ref: MessageRef::new("MSB-123"),
            rechnung: None,
            bestellung_ref: None,
            rechnungstyp: None,
            issued_wim: Some(WimInvoiceTerms {
                issued_dtm: "202606010000+00".into(),
                payer_role: WimPayer::Esa,
                due_date: date!(2026 - 11 - 30),
                amount_due: 90.into(),
                technology_change: false,
            }),
        };
        let request = CorrectnessRequest {
            process_id: None,
            invoice_ref: "MSB-123".into(),
            contact: "Messwesen".into(),
            contact_comm: "messwesen@example.org".into(),
            reason: "Preis A+B gilt.".into(),
        };
        let (_, text) = correctness_message(
            &data,
            &request,
            date!(2026 - 10 - 01),
            datetime!(2026-11-10 10:00 UTC),
            "C123",
        )
        .unwrap_or_else(|e| panic!("valid ESA COMDIS: {e:?}"))
        .into_document();
        assert!(
            text.contains("AJT+A99+E_0265'FTX+ACB+++Preis A?+B gilt.'"),
            "{text}"
        );
    }
}
