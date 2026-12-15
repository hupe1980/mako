//! GPKE (Strom) command wrappers and dispatchers.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;
use mako_gpke::{GpkeBeendigungZuordnungWorkflow, GpkeEogWorkflow};

// ── Per-command wrapper functions ─────────────────────────────────────────────
//
// Each is a named `fn` item (not a closure) so it satisfies the `for<'a> fn(...)`
// bound of `DispatchFn` and can be stored in a `static CommandDescriptor`.

pub(super) fn cmd_issue_quality_original<'a>(
    state: &'a CommandsApiState,
    payload: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(issue_quality_original(state, payload))
}

async fn issue_quality_original(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_gpke::{abrechnungsdaten as billing_data, anfrage_bestellung as order_data};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        message: String,
    }
    let body: Request = serde_json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    let (msg, pid) = super::reviewed_message(
        &body.message,
        edi_energy::MessageType::Utilmd,
        edi_energy::ReleaseTrack::Strom,
    )?;
    let invalid = |s: &str| DispatchError::InvalidPayload(s.to_owned());
    let reply = billing_data::reply_to(pid.as_u32())
        .ok_or_else(|| invalid("unsupported billing-data or individual-order original"))?;
    let edi_energy::AnyMessage::Utilmd(u) = &msg else {
        return Err(invalid("expected UTILMD"));
    };
    let [tx] = u.transactions() else {
        return Err(invalid("expected one UTILMD transaction"));
    };
    if tx.ide.qualifier != "24" {
        return Err(invalid("expected one SG4 IDE+24"));
    }
    let transaction = tx
        .vorgangsnummer()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("missing original IDE"))?;
    let (sender, receiver) = crate::adapters::message_parties(&msg)
        .ok_or_else(|| invalid("missing or ambiguous parties"))?;
    let individual = pid.as_u32() == 55553;
    let role = if individual { "MSB" } else { "NB" };
    let acts_as_issuer = ROLLE
        .try_with(|effective| effective.as_ref() == role)
        .unwrap_or_else(|_| state.configured_marktrollen.as_slice() == [role]);
    if !acts_as_issuer
        || super::geschaeftsdatenanfrage::issuing_party(state, &[role], None)? != sender
        || u.bgm().is_none_or(|b| b.document_code != "E03")
    {
        return Err(invalid(
            "the E03 message must identify the configured issuer",
        ));
    }
    let original = Box::new(mako_engine::payload::CompleteUtilmdPayload {
        pid: pid.as_u32(),
        sender: sender.into(),
        receiver: receiver.into(),
        vorgangsnummer: transaction.into(),
        nachricht: body.message,
    });
    let key = mako_gpke::utilmd_transaction_key(reply, sender, receiver, transaction);
    let name = if individual {
        order_data::WORKFLOW_NAME
    } else {
        billing_data::WORKFLOW_NAME
    };
    let lock = crate::ingest_dispatcher::business_key_locks();
    let _guard = lock.acquire(&key).await;
    match find_identity(state, &key, name).await {
        Ok(id) => {
            return Err(DispatchError::DuplicateProcess {
                process_id: id.process_id,
                malo_id: key,
            });
        }
        Err(DispatchError::ProcessNotFound { .. }) => {}
        Err(error) => return Err(error),
    }
    let wf = WorkflowId::new(name, latest_format_version());
    let id = if individual {
        let confirmation = super::super::market_reference::individual_order_key(u, &key)
            .ok_or_else(|| {
                invalid("55553 requires the confirmation document and transaction in SG6 Z42/Z43")
            })?;
        spawn_process::<order_data::GpkeAnfrageBestellungWorkflow>(
            &state.store,
            state.tenant_id,
            wf,
            order_data::AnfrageBestellungCommand::Issue(original),
            &[],
            &[&key, &confirmation],
        )
        .await?
    } else {
        spawn_process::<billing_data::GpkeAbrechnungsdatenWorkflow>(
            &state.store,
            state.tenant_id,
            wf,
            billing_data::AbrechnungsdatenCommand::Issue(original),
            &[],
            &[&key],
        )
        .await?
    };
    Ok(DispatchOutcome::Spawned { process_id: id })
}

pub(super) fn cmd_gpke_lieferbeginn_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_lf_anmeldung(s, p, 55001, "lieferbeginn_datum"))
}

pub(super) fn cmd_gpke_lieferende_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_lf_anmeldung(s, p, 55004, "lieferende_datum"))
}

pub(super) fn cmd_gpke_kuendigung_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_lf_anmeldung(s, p, 55016, "kuendigung_datum"))
}

pub(super) fn cmd_maloid_lieferbeginn_fortsetzen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_maloid_lieferbeginn_fortsetzen(s, p))
}

pub(super) fn cmd_gpke_nb_lieferende_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_nb_lieferende_antwort(s, p))
}

pub(super) fn cmd_gpke_nb_lieferende_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_nb_lieferende_antwort(s, p))
}

pub(super) fn cmd_gpke_beendigung_zuordnung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_beendigung_zuordnung_antwort(s, p, true))
}

pub(super) fn cmd_gpke_beendigung_zuordnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_beendigung_zuordnung_antwort(s, p, false))
}

pub(super) fn cmd_gpke_zuordnung_lf_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_zuordnung_lf_antwort(s, p, true))
}

pub(super) fn cmd_gpke_zuordnung_lf_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_zuordnung_lf_antwort(s, p, false))
}

/// `gpke.kuendigung.bestaetigen` — the LFA agrees to an inbound Kündigung (55017).
pub(super) fn cmd_gpke_kuendigung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_kuendigung_antwort(s, p))
}

/// `gpke.kuendigung.ablehnen` — the LFA refuses an inbound Kündigung (55018).
pub(super) fn cmd_gpke_kuendigung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_kuendigung_antwort(s, p))
}

pub(super) fn cmd_gpke_lieferbeginn_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_supplier_change_antwort(s, p, true))
}

pub(super) fn cmd_gpke_abrechnungsdaten_bearbeitungsstand<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_abrechnungsdaten_bearbeitungsstand(s, p))
}

pub(super) fn cmd_gpke_neuanlage_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_neuanlage_antwort(s, p, true))
}

pub(super) fn cmd_gpke_neuanlage_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_lf_neuanlage(s, p))
}

pub(super) fn cmd_gpke_neuanlage_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_neuanlage_antwort(s, p, false))
}

pub(super) fn cmd_gpke_lieferbeginn_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_supplier_change_antwort(s, p, false))
}

pub(super) fn cmd_gpke_lieferende_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_supplier_change_antwort(s, p, true))
}

pub(super) fn cmd_gpke_lieferende_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_supplier_change_antwort(s, p, false))
}

pub(super) fn cmd_gpke_lieferbeginn_aktivieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_lf_activate(s, p))
}

pub(super) fn cmd_gpke_sperrung_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_sperrung_ausfuehrung(s, p, true))
}

pub(super) fn cmd_gpke_sperrung_fehlgeschlagen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_sperrung_ausfuehrung(s, p, false))
}

pub(super) fn cmd_gpke_sperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_sperrung_lf_beauftragen(s, p, 17115))
}

pub(super) fn cmd_gpke_entsperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_sperrung_lf_beauftragen(s, p, 17117))
}

pub(super) fn cmd_gpke_sperrung_stornieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_sperrung_lf_stornieren(s, p))
}

pub(super) fn cmd_gpke_abrechnung_annehmen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        // The ERP (or invoicd) must supply the original INVOIC message-ref so
        // we can route to the correct billing process.
        let invoice_ref = extract_invoice_ref(p)?;
        let message_ref = remadv_message_ref(p);
        let identity = decision_identity(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "gpke-abrechnung",
            p,
        )
        .await?;
        dispatch_to_identity::<GpkeAbrechnungWorkflow, _>(s, identity, &[], || {
            InvoicCommand::SettleInvoice {
                message_ref: message_ref.clone(),
            }
        })
        .await
    })
}

pub(super) fn cmd_gpke_abrechnung_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(async move {
        let invoice_ref = extract_invoice_ref(p)?;
        let reason = p
            .get("ablehnungsgrund")
            .and_then(|v| v.as_str())
            .unwrap_or("Automatisch ermittelte Abweichung")
            .to_owned();
        let message_ref = remadv_message_ref(p);
        let antwort = remadv_antwort(p);
        let identity = decision_identity(
            s,
            &crate::ingest_dispatcher::rechnungsempfaenger_key(&invoice_ref),
            "gpke-abrechnung",
            p,
        )
        .await?;
        dispatch_to_identity::<GpkeAbrechnungWorkflow, _>(s, identity, &[], || {
            InvoicCommand::DisputeInvoice {
                message_ref: message_ref.clone(),
                reason: reason.clone(),
                antwort: antwort.clone(),
            }
        })
        .await
    })
}

/// Dispatch a GPKE LF-side Anmeldung (Lieferbeginn / Lieferende / Kündigung).
///
/// 1. Extract `malo_id` and `process_date_field` from the ERP payload — on
///    the Anmeldung 55001 the typed body
///    [`mako_markt::commands::GpkeLieferbeginnAnmelden`], whose `SG4 STS+7`,
///    Bilanzkreis and Kunde are Muss (UTILMD AHB Strom 2.2 Kap. 8.2).
/// 2. Resolve the NB MP-ID from the MaLo cache.
/// 3. Render the Anfrage and hold it against its profile — the pre-send
///    gate's check — then spawn a new `GpkeLfAnmeldungWorkflow` process.
/// 4. Execute `InitiateAnmeldung` — writes the `Initiated` event and enqueues
///    the outbound UTILMD outbox entry atomically.
/// 5. Register the NB-response deadline the Prüfidentifikator publishes —
///    11:00 Uhr des 1. Werktags nach dem ÜT for a 55001 Anmeldung
///    (BK6-24-174 GPKE Teil 2), never a flat 24 hours.
pub(super) async fn dispatch_lf_anmeldung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid_code: u32,
    process_date_key: &str,
) -> Result<DispatchOutcome, DispatchError> {
    // ── Extract ERP-supplied fields ───────────────────────────────────────────
    //
    // The Anmeldung 55001 is read as its typed body: `SG4 STS+7` and the
    // Bilanzkreis are Muss in its column, and a key the body does not declare
    // is a typo, never a field read as absent.
    use mako_gpke::lf_anmeldung::{ANMELDUNG_ERGAENZUNG, ANMELDUNG_PID};
    let anmeldung = pid_code == ANMELDUNG_PID;
    let kundendaten = if anmeldung {
        let body: mako_markt::commands::GpkeLieferbeginnAnmelden =
            mako_service::json_from_value(payload.clone()).map_err(|e| {
                DispatchError::InvalidPayload(format!(
                    "gpke.lieferbeginn.anmelden payload: {e} — `SG4 STS+7` (E01/E03), the \
                     `SG8 SEQ+Z79` Bilanzkreis and the Kunde are Muss on the Anmeldung 55001 \
                     (UTILMD AHB Strom 2.2 Kap. 8.2, S. 73–86)"
                ))
            })?;
        Some(Box::new(kundendaten_55001(&body).map_err(|fehlend| {
            DispatchError::InvalidPayload(format!(
                "gpke.lieferbeginn.anmelden: the Anmeldung 55001 cannot carry: {}",
                fehlend.join("; ")
            ))
        })?))
    } else {
        None
    };
    let malo_id = extract_malo_id(payload)?;

    let process_date = payload
        .get(process_date_key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "payload must contain \"{process_date_key}\" (ISO-8601 date string)",
            ))
        })?
        .to_owned();

    // ── Resolve NB MP-ID from MaLo cache ───────────────────────────────────────
    //
    // `data_market_location_network_operators` is a time-sliced list of NBs.
    // We take the entry with the latest `execution_time_from` that has no
    // `execution_time_until` (i.e. the currently active NB).
    let malo_record = state
        .malo_cache
        .get(malo_id.as_str())
        .await
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string())))?
        .ok_or_else(|| DispatchError::MaloNotFound(malo_id.to_string()))?;

    let nb_mp_id = malo_record
        .data_market_location
        .data_market_location_network_operators
        .iter()
        // Prefer currently open time slice (no execution_time_until) or latest.
        .max_by_key(|p| (p.execution_time_until.is_none(), &p.execution_time_from))
        .map(|p| MarktpartnerCode::new(format!("{:013}", p.market_partner_id)))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "MaLo {malo_id} in cache has no network_operator entry — \
             the NB MP-ID cannot be resolved",
            ))
        })?;

    // ── Receiver and the Abmeldung/Kündigung STS+7 ───────────────────────────
    //
    // The Kündigung 55016 is „LFN an LFA": it goes to the Altlieferant the
    // caller names, never to the grid operator. Its column admits one
    // Transaktionsgrund, `E03`. The Abmeldung 55004 and the Kündigung each
    // carry a Lokationsart Ergänzung; where the caller states none it is the
    // NB's own fact about the Marktlokation — its MaLo-Ident `energyDirection`
    // (`ZW4` verbrauchende, `ZW3` erzeugende); a Tranche (`ZW5`) or a ruhende
    // Marktlokation (`ZAP`) the caller has to name.
    use mako_gpke::lf_anmeldung::{ABMELDUNG_PID, KUENDIGUNG_GRUND, KUENDIGUNG_PID};
    let kuendigung = pid_code == KUENDIGUNG_PID;
    let receiver = if kuendigung {
        let lfa = require_payload_str(payload, "lfa_mp_id")?;
        let lfa = rubo4e::identifiers::MarktpartnerId::new(lfa.trim()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "gpke.kuendigung.anmelden: lfa_mp_id {lfa:?} is not an MP-ID: {e}"
            ))
        })?;
        MarktpartnerCode::new(lfa.to_string())
    } else {
        nb_mp_id
    };
    let stated = |key: &str| {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let transaktionsgrund = if kuendigung {
        Some(KUENDIGUNG_GRUND.to_owned())
    } else {
        stated("transaktionsgrund")
    };
    // The 55001's Ergänzung, where unstated, is `ZW4`: the LF names a ruhende
    // Marktlokation with it too (UTILMD AHB Strom 2.2 Kap. 5.5.2.4, S. 49).
    let transaktionsgrund_ergaenzung = stated("transaktionsgrund_ergaenzung").or_else(|| {
        if anmeldung {
            return Some(ANMELDUNG_ERGAENZUNG.to_owned());
        }
        (pid_code == ABMELDUNG_PID || kuendigung).then(|| {
            use energy_api::models::electricity::EnergyDirection;
            match malo_record.data_market_location.energy_direction {
                EnergyDirection::Consumption => "ZW4".to_owned(),
                EnergyDirection::Production => "ZW3".to_owned(),
            }
        })
    });

    // ── Build typed domain command ────────────────────────────────────────────
    let pid = Pruefidentifikator::new(pid_code).map_err(DispatchError::InvalidPayload)?;

    let sender = state.own_mp_id(&["LF"], "")?;
    let vorgangsnummer = super::vorgangsnummer::neu("T");
    let reply_key =
        mako_gpke::utilmd_transaction_key(pid_code, &sender, receiver.as_str(), &vorgangsnummer);
    let domain_cmd = LfAnmeldungCommand::InitiateAnmeldung {
        vorgangsnummer,
        pid,
        sender: MarktpartnerCode::new(sender),
        receiver,
        location_id: malo_id.clone(),
        process_date,
        // `SG4 STS+7` Transaktionsgrund — Muss on every Anfrage, checked
        // against the column by the workflow and the profile below.
        transaktionsgrund,
        // `SG8 SEQ+Z79` Produktpaket — Muss on 55001 / 55077. The workflow
        // refuses an Anmeldung without one rather than sending a message the
        // NB cannot act on (UTILMD AHB Strom 2.2 Kap. 5.3).
        bilanzkreis: payload
            .get("bilanzkreis")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        // `SG4 STS+7` DE 9013 element 3. On 55077 the column admits only the
        // three Geschäftsvorfälle; the workflow refuses an Anmeldung that
        // states none rather than letting the renderer default to the
        // verbrauchende `ZW4`.
        transaktionsgrund_ergaenzung,
        // `SG8 SEQ+Z79` Produkt `9991000002090` — Muss in Geschäftsvorfall 3
        // (Codeliste der Konfigurationen 1.4 Kap. 6.1.1). A bare string is the
        // prozentuale Aufteilung. The object names the property and its applicable value.
        tranchengroesse: payload.get("tranchengroesse").cloned(),
        // `SG8 SEQ+Z01`, `SEQ+Z75` and the `SG12` Kunde — Muss on 55001.
        kundendaten,
    };

    // Every Anfrage is rendered and held against its profile before anything
    // is written — the check the pre-send gate runs.
    {
        use mako_engine::workflow::Workflow as _;
        let out = GpkeLfAnmeldungWorkflow::handle(
            &mako_gpke::lf_anmeldung::LfAnmeldungState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &out.outbox,
        )?;
    }

    // ── Duplicate guard ───────────────────────────────────────────────────────
    //
    // Blocks only while an Anmeldung is still running (`Pending`/`Active`); a
    // `Rejected` one does not retire the MaLo, so the LF's corrected Anmeldung
    // goes through. See `find_occupying_process` for why presence in the
    // correlation index is not the question, and `LfAnmeldungState`'s
    // `OccupiesBusinessKey` impl for the per-state decision.
    let occupancy = find_occupying_process::<GpkeLfAnmeldungWorkflow>(
        state,
        malo_id.as_str(),
        mako_gpke::lf_anmeldung::WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id    = %malo_id,
            process_id = %dup_id,
            "anmelden refused: an Anmeldung is still running for this MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    // ── Spawn: events, the UTILMD outbox entry, the Frist and the MaLo key ────
    //
    // One atomic write (`spawn_process`): the MaLo key is how the duplicate
    // guard above and the Phase-3 answers (`gpke.lieferbeginn.bestaetigen`,
    // `…ablehnen`, `…aktivieren`) find this process, so it lands with the
    // UTILMD or not at all.
    let workflow_id = current_workflow_id();

    // ── Build the NB-response deadline before the atomic write ───────────────
    //
    // The window is the one the Festlegung publishes for this Prüfidentifikator
    // — for a Strom Anmeldung 11:00 Uhr des 1. Werktags nach dem ÜT
    // (BK6-24-174 GPKE Teil 2, SD Lieferbeginn Nr. 5/6), for a Gas Anmeldung
    // Ablauf des 4. Werktags (GeLi Gas 3.0 Kap. 3.2.3). It is **not** 24 wall-
    // clock hours: that number is in no Festlegung, and it is wrong in both
    // directions — it fires on a Saturday for a Friday Anmeldung, and it
    // reports a Tuesday-morning Frist as still running until Tuesday night.
    //
    // The command captures business time here so the window starts when the
    // ERP request is received, not when the store write completes.
    //
    // The label must be the one `GpkeLfAnmeldungWorkflow::on_deadline` matches;
    // a label it does not know produces a deadline that fires into `_ => None`
    // and never transitions the process. `deadline_labels.rs` pins that.
    let sent_at = state.store.business_clock().now();
    let window = mako_fristen::antwort::operator_window(pid_code, sent_at);
    if !window.is_regulatory {
        tracing::warn!(
            pid = pid_code,
            due_at = %window.deadline,
            "no published Antwortfrist for this PID — the NB-response window is an \
             operating convention, not a regulatory deadline",
        );
    }
    let process_id = spawn_process::<GpkeLfAnmeldungWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(
            mako_gpke::lf_anmeldung::NB_RESPONSE_WINDOW_LABEL,
            window.deadline,
        )],
        &[malo_id.as_str(), &reply_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// The Kunde's facts a 55001 carries, from its body (UTILMD AHB Strom 2.2
/// Kap. 8.2): the Gruppenzuordnung `SG8 SEQ+Z01` (S. 83), the Grundlage nach
/// EnFG `SG8 SEQ+Z75` (S. 85), and `SG12 NAD+Z09` Kunde des Lieferanten with
/// `NAD+Z04` his Korrespondenzanschrift (S. 86).
///
/// # Errors
///
/// Every defect, named with its segment.
fn kundendaten_55001(
    a: &mako_markt::commands::GpkeLieferbeginnAnmelden,
) -> Result<mako_gpke::lf_anmeldung::Kundendaten, Vec<String>> {
    use super::eog_stammdaten::{anschrift_elemente, c080, nad, name_of};
    let maengel = a.maengel();
    if !maengel.is_empty() {
        return Err(maengel);
    }
    let (Some((parts, format)), Some(adresse)) = (
        name_of(&a.kunde),
        a.kunde.anschrift.as_ref().and_then(anschrift_elemente),
    ) else {
        return Err(vec![
            "kunde (SG12 NAD+Z09/Z04): name and anschrift do not fill the NAD".to_owned(),
        ]);
    };
    let name = c080(&parts, format);
    let mut stammdaten = mako_engine::payload::Stammdaten::default();
    use edi_energy::utilmd_codes::nad as q;
    stammdaten
        .sg12
        .push(nad(q::KUNDE_DES_LF, vec![], name.clone(), None));
    stammdaten.sg12.push(nad(
        q::KORRESPONDENZANSCHRIFT_KUNDE,
        vec![],
        name,
        Some(&adresse),
    ));
    Ok(mako_gpke::lf_anmeldung::Kundendaten {
        haushaltskunde: a.haushaltskunde,
        enfg_grundlage: a.enfg_grundlage.clone(),
        enfg_grund: a.enfg_grund.clone(),
        stammdaten,
    })
}

/// Dispatch `maloid.lieferbeginn.fortsetzen` — auto-continue to GPKE PID 55001
/// after a MaLo-ID identification has completed.
///
/// ## Flow
///
/// 1. ERP receives `MaloIdentified` ERP event with `tx_id`.
/// 2. ERP calls `POST /api/v1/commands`:
///    ```json
///    {
///      "command": "maloid.lieferbeginn.fortsetzen",
///      "marktrolle": "LF",
///      "payload": {
///        "tx_id":              "<tx_id from the maloId request>",
///        "lieferbeginn_datum": "2026-10-01",
///        "transaktionsgrund":  "E03",
///        "bilanzkreis":        "11XBK-LF-------9",
///        "haushaltskunde":     true,
///        "enfg_grundlage":     "ZG1",
///        "kunde":              { "nachname": "…", "anschrift": { … } }
///      }
///    }
///    ```
/// 3. `makod` looks up `(malo_id, nb_mp_id)` from the `mc_txres/` cache using
///    the `tx_id` — no need for the ERP to track the MaLo-ID.
/// 4. Dispatches `LfAnmeldungCommand::InitiateAnmeldung` (PID 55001) with the
///    resolved MaLo and the caller's contract facts, exactly like
///    `gpke.lieferbeginn.anmelden` — the same typed body, the same refusals.
///
/// ## Error cases
///
/// - `tx_id` unknown or result not yet cached → `422 tx_id_not_resolved`.
/// - `tx_id` resolved but `nb_mp_id` is empty → falls back to MaLo cache lookup.
pub(super) async fn dispatch_maloid_lieferbeginn_fortsetzen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    // ── Extract tx_id and lieferbeginn_datum ──────────────────────────────────
    let tx_id = payload
        .get("tx_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"tx_id\" (the MaLo-ID request transaction ID)".into(),
            )
        })?
        .to_owned();

    let lieferbeginn_datum = payload
        .get("lieferbeginn_datum")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"lieferbeginn_datum\" (ISO-8601 date, e.g. \"2026-10-01\")"
                    .into(),
            )
        })?
        .to_owned();

    // ── Look up resolved result from tx_id cache ──────────────────────────────
    let resolved = state
        .maloid_result_cache
        .get_result(&state.tenant_id.to_string(), &tx_id)
        .await
        .map_err(|e| DispatchError::Engine(
            mako_engine::error::EngineError::store(e.to_string()),
        ))?
        .ok_or_else(|| DispatchError::InvalidPayload(format!(
            "tx_id {tx_id:?} not found in result cache — \
             the MaLo-ID identification may not yet have completed (positive callback not yet delivered). \
             Retry after receiving the MaloIdentified ERP event, or use \
             gpke.lieferbeginn.anmelden with an explicit malo_id.",
        )))?;

    // ── Build the synthetic ERP payload for dispatch_lf_anmeldung ────────────
    //
    // The caller's contract facts — `SG4 STS+7`, the Bilanzkreis and the
    // Kunde, Muss on the 55001 — travel with it; the typed 55001 body refuses
    // an absent one.
    let mut synthetic_payload = serde_json::json!({
        "malo_id":           resolved.malo_id,
        "lieferbeginn_datum": lieferbeginn_datum,
    });
    for key in [
        "transaktionsgrund",
        "transaktionsgrund_ergaenzung",
        "bilanzkreis",
        "haushaltskunde",
        "enfg_grundlage",
        "enfg_grund",
        "kunde",
    ] {
        if let Some(v) = payload.get(key) {
            synthetic_payload[key] = v.clone();
        }
    }

    tracing::info!(
        tx_id            = %tx_id,
        malo_id          = %resolved.malo_id,
        nb_mp_id           = %resolved.nb_mp_id,
        lieferbeginn_dat = %lieferbeginn_datum,
        "maloid.lieferbeginn.fortsetzen: resolved tx_id — dispatching PID 55001"
    );

    dispatch_lf_anmeldung(state, &synthetic_payload, 55001, "lieferbeginn_datum").await
}

/// Read an LF answer out of an ERP command payload.
///
/// | Field | Required | Wire slot |
/// |---|---|---|
/// | `antwort_code` | ✓ | `SG4 STS+E01` DE 9013 |
/// | `antwort_codeliste` | — | `SG4 STS+E01` DE 1131 (absent on the Gas Codelisten) |
/// | `bemerkung` | — | `FTX+ACB` Erläuterung |
/// | `termin` | — | `SG4 DTM+93`, `YYYYMMDD`, when the answer states its own date |
///
/// The code is **validated against its EBD** before it goes anywhere: a code
/// the named tree does not publish is a rejected command, not a message the
/// counterparty gets to refuse. Whether the answer is a Bestätigung or an
/// Ablehnung is read from the code's published Cluster — the caller does not
/// get a separate say, which is what kept `A35` „Vertragsbindung" from ever
/// riding a Bestätigungs-PID.
fn extract_lf_antwort(
    payload: &serde_json::Value,
    default_ebd: Option<&str>,
) -> Result<mako_gpke::LfAntwort, DispatchError> {
    let antwort_code = payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "payload must contain \"antwort_code\" — the EBD Antwortcode for \
                 SG4 STS+E01. The AHB marks that segment Muss on every \
                 Antwortnachricht{}",
                default_ebd
                    .map(|e| format!(", and restricts the code to the {e} cluster"))
                    .unwrap_or_default()
            ))
        })?
        .to_owned();

    let ebd = payload
        .get("antwort_codeliste")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .or_else(|| default_ebd.map(ToOwned::to_owned));

    // `antwort_tree` is the **lookup key**, `antwort_codeliste` the DE 1131 wire
    // value. They differ for Gas, whose Codelisten the MIG does not name in the
    // segment: without the key a Gas answer could carry any string at all.
    let tree = payload
        .get("antwort_tree")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .or_else(|| ebd.clone());

    // Resolve the code inside its own tree. `A02` means three different things
    // across E_0607, E_0622 and E_0609, so a bare code is not checkable.
    let zustimmung = match tree.as_deref() {
        Some(tree) => {
            let entry = mako_pruefung::codes::lookup(tree, &antwort_code).ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "Antwortcode {antwort_code:?} is not published by {tree}. \
                     Only codes from that Entscheidungsbaum's Codeliste are admissible."
                ))
            })?;
            entry.ist_zustimmung().ok_or_else(|| {
                DispatchError::InvalidPayload(format!(
                    "Antwortcode {antwort_code:?} belongs to {tree}, whose Cluster is \"{}\" \
                     — not the Zustimmung/Ablehnung pair this answer's PID is derived from.",
                    entry.cluster.label(),
                ))
            })?
        }
        None => {
            // Neither key nor wire value: the caller must state the cluster,
            // and nothing validates the code.
            payload
                .get("zustimmung")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "an answer without an \"antwort_tree\" or \"antwort_codeliste\" must \
                         state \"zustimmung\": the cluster decides the response PID and \
                         cannot be derived from an unresolved code"
                            .into(),
                    )
                })?
        }
    };

    Ok(mako_gpke::LfAntwort {
        tranche: None,
        antwort_code,
        ebd,
        zustimmung,
        bemerkung: payload
            .get("bemerkung")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        // Its own key. A Bilanzkreis in `bemerkung` would go out as `FTX+ACB`,
        // which the UTILMD AHB admits on the 55609 Ablehnung only, and leave
        // the Muss Produktpaket of the 55608 Bestätigung empty.
        bilanzkreis: payload
            .get("bilanzkreis")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        termin: payload
            .get("termin")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        // `SG4 STS+7` DE 9013 element 3 on the *answer*. The Anmeldung's `ZW4`
        // is not admitted there — 55002 takes `ZW6` (pauschal), `ZW7`
        // (gemessen) or `ZAP` (ruhend), and only the NB knows which. Left
        // unset, the workflow states `ZW7`, the ordinary case.
        malo_art: payload
            .get("malo_art")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        // `SG6 RFF+Z60` — the Produktpaket-ID from the Anmeldung the NB will
        // implement. Muss on a Bestätigung.
        geplantes_produktpaket: payload
            .get("geplantes_produktpaket")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        // `SG8 SEQ+Z98 SG10 CCI+++ZB3` — the MaLo's Messstellenbetreiber.
        malo_msb: payload
            .get("malo_msb")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| {
                DispatchError::InvalidPayload(format!(
                    "\"malo_msb\" must be {{\"mp_id\": …, \"grundzustaendig\": bool}}: {e}"
                ))
            })?,
        // `SG5 LOC+Z17` + `SG8 SEQ+ZF3` — the Messlokationen behind a gemessene
        // Marktlokation, each with its own Messstellenbetreiber.
        messlokationen: payload
            .get("messlokationen")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| {
                DispatchError::InvalidPayload(format!(
                    "\"messlokationen\" must be a list of {{\"melo_id\": …, \"msb\": \
                     {{\"mp_id\": …, \"grundzustaendig\": bool}}}}: {e}"
                ))
            })?
            .unwrap_or_default(),
    })
}

/// Dispatch the LFA's answer to an inbound **Kündigung** (55016, EBD `E_0614`).
///
/// Both `gpke.kuendigung.bestaetigen` and `.ablehnen` land here: which of
/// 55017 / 55018 goes out is decided by the Antwortcode's published Cluster,
/// not by which command name the ERP happened to call. `A03` „Vertrag wurde
/// bereits zum angefragten Kündigungstermin gekündigt" is a **Zustimmung**
/// despite reading like a complaint, and a command-name-driven split would send
/// it as an Ablehnung.
///
/// The inbound 55016 runs on its own `gpke-kuendigung` workflow, so an LFA
/// answer can never resume the grid operator's Anmeldung on the same MaLo.
pub(super) async fn dispatch_kuendigung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let antwort = extract_lf_antwort(payload, Some(mako_pruefung::codes::EBD_KUENDIGUNG))?;

    dispatch_to_process::<mako_gpke::GpkeKuendigungWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_gpke::kuendigung::WORKFLOW_NAME,
        move || mako_gpke::KuendigungCommand::SendAntwort { antwort },
    )
    .await
}

/// Dispatch LF's response to a NB-initiated Lieferende (PIDs 55008/55009).
///
/// Called for `gpke.nb-lieferende.bestaetigen` (→ 55008 Bestätigung) and
/// `gpke.nb-lieferende.ablehnen` (→ 55009 Ablehnung).
///
/// The LF receives PID 55007 Ankündigung via AS4 (auto-spawned by the ingest
/// dispatcher). After review, the ERP operator calls this command to send the
/// formal response. The APERAK is its own 45-minute clock (APERAK AHB 1.1
/// Kap. 2.4.1); the business answer is due inside 55007's published Antwortfrist.
///
/// ## Required payload fields
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID identifying the process |
/// | `reason` | string (opt.) | Rejection reason — mandatory when `accepted = false` |
pub(super) async fn dispatch_gpke_nb_lieferende_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let antwort = extract_lf_antwort(payload, Some(mako_pruefung::codes::EBD_ABMELDUNG))?;

    dispatch_to_process::<GpkeLfAbmeldungWorkflow, _>(
        state,
        malo_id.as_str(),
        "gpke-lf-abmeldung",
        move || mako_gpke::LfAbmeldungCommand::SendAntwort { antwort },
    )
    .await
}

/// Dispatch the LFA's response to an `Anfrage zur Beendigung der Zuordnung`
/// (inbound PID 55010, EBD **E_0624**).
///
/// Called for `gpke.beendigung-zuordnung.bestaetigen` (→ 55011 Bestätigung) and
/// `gpke.beendigung-zuordnung.ablehnen` (→ 55012 Ablehnung).
///
/// The ingest dispatcher spawns `gpke-beendigung-zuordnung` on an inbound 55010
/// and registers the business Frist `mako_fristen::antwort` publishes for it.
///
/// ## Required payload fields
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID identifying the process |
/// | `reason` | string (opt.) | Rejection reason — mandatory when `accepted = false` |
async fn dispatch_gpke_beendigung_zuordnung_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let antwort = extract_lf_antwort(
        payload,
        Some(mako_pruefung::codes::EBD_BEENDIGUNG_ZUORDNUNG),
    )?;

    if antwort.zustimmung != accepted {
        return Err(DispatchError::InvalidPayload(
            "the Antwortcode must match the requested decision".into(),
        ));
    }
    let key = mako_gpke::beendigung_zuordnung::lfa_key(malo_id.as_str());
    let identity = decision_identity(state, &key, "gpke-beendigung-zuordnung", payload).await?;
    dispatch_to_identity::<GpkeBeendigungZuordnungWorkflow, _>(state, identity, &[], move || {
        mako_gpke::BeendigungZuordnungCommand::SendAntwort { antwort }
    })
    .await
}

/// Answer the LFN's 55607 from the EBD its Anwendungsfall determines
/// (UTILMD AHB Strom 2.2, pp. 145–151, conditions [161]–[164]).
pub(super) async fn dispatch_gpke_zuordnung_lf_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let lfn = state.own_mp_id(&["LF"], "")?;
    let malo = extract_malo_id(payload)?;
    let identity = decision_identity(
        state,
        malo.as_str(),
        mako_gpke::ankuendigung_zuordnung_lf::WORKFLOW_NAME,
        payload,
    )
    .await?;
    dispatch_to_identity_in_version::<GpkeAnkuendigungZuordnungLfWorkflow, _>(
        state,
        identity,
        |current, _| {
            let data = current
                .data()
                .filter(|data| data.receiver.as_str() == lfn)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "the selected announcement must address the configured LFN".into(),
                    )
                })?;
            let tree = data
                .transaktionsgrund_ergaenzung
                .as_deref()
                .and_then(mako_pruefung::ZuordnungsFall::from_ergaenzung)
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(
                        "the 55607 has no published Anwendungsfall".into(),
                    )
                })?
                .ebd();
            let antwort = extract_lf_antwort(payload, Some(tree))?;
            if antwort.ebd.as_deref() != Some(tree)
                || payload
                    .get("antwort_tree")
                    .is_some_and(|t| t.as_str() != Some(tree))
                || antwort.zustimmung != accepted
            {
                return Err(DispatchError::InvalidPayload(format!(
                    "the answer must match the requested decision and its 55607 tree {tree}"
                )));
            }
            Ok(AnkuendigungZuordnungLfCommand::SendAntwort { antwort })
        },
    )
    .await
}

/// Dispatch the NB's decision (Bestätigung or Ablehnung) to an existing
/// `GpkeSupplierChangeWorkflow` process looked up by `malo_id`.
///
/// Called for `gpke.lieferbeginn.bestaetigen`, `gpke.lieferbeginn.ablehnen`,
/// `gpke.lieferende.bestaetigen`, `gpke.lieferende.ablehnen`.
///
/// ## Required payload fields
///
/// | Field | Required | Wire slot |
/// |---|---|---|
/// | `malo_id` | ✓ | Marktlokations-ID identifying the NB-side process |
/// | `antwort_code` | ✓ | `SG4 STS+E01` DE 9013 |
/// | `antwort_codeliste` | — | `SG4 STS+E01` DE 1131 (absent on the Gas Codelisten) |
/// | `zustimmung` | Gas only | the cluster, which the Gas code alone cannot give |
/// | `bemerkung` | — | `FTX+ACB` Erläuterung |
///
/// The NB's own answer is validated exactly like the LF's: the code is resolved
/// inside its tree and the **published Cluster decides the response PID**, so
/// `gpke.lieferbeginn.bestaetigen` carrying an Ablehnungscode is a rejected
/// command rather than a 55002 stating a refusal. The `accepted` flag the
/// command name implies is checked against that cluster, not trusted.
pub(super) async fn dispatch_supplier_change_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let mut antwort = extract_lf_antwort(payload, None)?;

    if antwort.zustimmung != accepted {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {:?} is a {} in {}, but the command asks for a{}. The published              Cluster decides the response PID; the two may not disagree.",
            antwort.antwort_code,
            if antwort.zustimmung {
                "Zustimmung"
            } else {
                "Ablehnung"
            },
            antwort.ebd.as_deref().unwrap_or("its Gas Codeliste"),
            if accepted {
                " Bestätigung"
            } else {
                "n Ablehnung"
            },
        )));
    }

    let identity =
        decision_identity(state, malo_id.as_str(), "gpke-supplier-change", payload).await?;
    let proposed = payload
        .get("lfa_lieferende")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| {
                    DispatchError::InvalidPayload("lfa_lieferende must be a date".into())
                })
                .and_then(super::eog_stammdaten::stichtag)
        })
        .transpose()?;
    let lfa_lieferende = if accepted {
        confirmed_strom_end(state, &identity, proposed).await?
    } else if proposed.is_some() {
        return Err(DispatchError::InvalidPayload(
            "a refusal cannot set an incumbent end date".into(),
        ));
    } else {
        None
    };
    if accepted
        && !probe::active()
        && payload.get("process_id").is_some()
        && let actor @ (Akteur::Freigabe { .. } | Akteur::System) = befehls_akteur()?
    {
        use mako_engine::event_store::EventStore as _;
        use mako_gpke::wechselprozesse::SupplierChangeEvent;
        let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &identity.process_id);
        let history = state.store.load(&stream).await?;
        let committed = history.iter().find(|event| {
            event.akteur == actor && event.event_type.as_ref() == "SupplierChangeAntwortGesendet"
        });
        if let Some(event) = committed
            && let SupplierChangeEvent::AntwortGesendet {
                confirmation_digest: Some(stored),
                tranche,
                ..
            } = serde_json::from_value(event.payload.clone()).map_err(|e| {
                DispatchError::Engine(mako_engine::error::EngineError::Deserialization(
                    e.to_string(),
                ))
            })?
        {
            antwort.tranche = tranche;
            let digest = mako_gpke::wechselprozesse::confirmation_digest(
                &antwort,
                lfa_lieferende.as_deref(),
            )
            .map_err(mako_engine::error::EngineError::from)?;
            if stored == digest {
                return Ok(DispatchOutcome::Dispatched {
                    process_id: identity.process_id,
                });
            }
            return Err(DispatchError::InvalidPayload(
                "the decision differs from the committed confirmation".into(),
            ));
        }
    }
    let mut displacements = None;
    if accepted {
        let process = mako_engine::process::Process::<GpkeSupplierChangeWorkflow, _>::from_identity(
            std::sync::Arc::clone(&state.store),
            identity.clone(),
        );
        let current = process.state().await?;
        let mut future = Vec::new();
        if let Some(data) = current.initiated_data()
            && data.pruefidentifikator.as_u32() == 55_077
            && matches!(
                data.transaktionsgrund_ergaenzung.as_deref(),
                Some("ZW1" | "ZW2")
            )
        {
            let on = super::eog_stammdaten::stichtag(&data.process_date)?;
            let id = data.location_id.as_str();
            let missing = || DispatchError::StammdatenUnvollstaendig {
                malo_id: id.to_owned(),
                fehlend: vec![format!(
                    "parent Marktlokation, allocated Tranche and percentage for this application on {on}"
                )],
            };
            let reader = state.marktd_client.as_ref().ok_or_else(missing)?;
            let (parent, tranche, share) =
                if data.transaktionsgrund_ergaenzung.as_deref() == Some("ZW1") {
                    let record = reader
                        .get_versorgung_for_tranche(id, on)
                        .await
                        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
                        .ok_or_else(missing)?;
                    let assignment = record.named_tranche_on(id, on).ok_or_else(missing)?;
                    future = super::collect_displacements(
                        state,
                        mako_engine::types::Sparte::Strom,
                        &record,
                        data.grid_operator.as_str(),
                        Some(id),
                        on,
                        None,
                    )
                    .await?;
                    (
                        record.malo_id.to_string(),
                        id.to_owned(),
                        assignment.prozent,
                    )
                } else {
                    let share = data
                        .tranchengroesse_prozent
                        .as_deref()
                        .and_then(edi_energy::utilmd_codes::prozent_hundertstel)
                        .map(|p| rust_decimal::Decimal::new(i64::from(p), 2))
                        .ok_or_else(missing)?;
                    let record = reader
                        .get_versorgung(id)
                        .await
                        .map_err(|e| DispatchError::MarktdUnavailable(e.to_string()))?
                        .filter(|r| r.malo_id.as_ref() == id)
                        .ok_or_else(missing)?;
                    let total = record
                        .aktive_am(on)
                        .try_fold(share, |total, a| total.checked_add(a.prozent));
                    if total.is_none_or(|p| p > rust_decimal::Decimal::ONE_HUNDRED) {
                        return Err(DispatchError::JointTrancheInformationUnresolved);
                    }
                    let tranche = record
                        .assigned_new_tranche(
                            identity.process_id.as_uuid(),
                            data.new_supplier.as_str(),
                            on,
                            share,
                        )
                        .ok_or_else(missing)?;
                    future = super::collect_displacements(
                        state,
                        mako_engine::types::Sparte::Strom,
                        &record,
                        data.grid_operator.as_str(),
                        Some(tranche),
                        on,
                        None,
                    )
                    .await?;
                    (id.to_owned(), tranche.to_owned(), share)
                };
            antwort.tranche = Some(Box::new(mako_gpke::wechselprozesse::ConfirmedTranche {
                parent: mako_engine::types::MaLo::new(parent),
                tranche: mako_gpke::NeuanlageTranche {
                    tranche_id: mako_engine::types::MaLo::new(tranche),
                    basis: "ZD1".to_owned(),
                    prozent: Some(share.normalize().to_string()),
                },
            }));
        } else if let Some(data) = current
            .initiated_data()
            .filter(|d| matches!(d.pruefidentifikator.as_u32(), 55_001 | 55_077))
        {
            let on = super::eog_stammdaten::stichtag(&data.process_date)?;
            let end = data
                .fixed_term
                .as_ref()
                .map(|t| super::eog_stammdaten::stichtag(&t.end))
                .transpose()?;
            let record = super::supply_record(
                state,
                data.location_id.as_str(),
                data.grid_operator.as_str(),
            )
            .await?;
            future = super::collect_displacements(
                state,
                mako_engine::types::Sparte::Strom,
                &record,
                data.grid_operator.as_str(),
                None,
                on,
                end,
            )
            .await?;
        }
        if !future.is_empty() {
            use mako_engine::event_store::EventStore as _;
            let stream =
                mako_engine::ids::StreamId::for_process(state.tenant_id, &identity.process_id);
            let history = state.store.load(&stream).await?;
            let first = history.first().ok_or_else(|| {
                DispatchError::InvalidPayload("missing originating Anmeldung".into())
            })?;
            let received = first.received_at.ok_or_else(|| {
                DispatchError::InvalidPayload(
                    "the 55038 requires the original physical Anmeldung receipt".into(),
                )
            })?;
            let data = current.initiated_data().ok_or_else(|| {
                DispatchError::InvalidPayload("missing originating assignment".into())
            })?;
            let rule = match data.pruefidentifikator.as_u32() {
                55_001 => mako_fristen::meldung::meldepflicht(55_001, 55_038),
                55_077 => mako_fristen::meldung::meldepflicht(55_077, 55_038),
                _ => None,
            }
            .ok_or_else(|| DispatchError::InvalidPayload("missing 55038 dispatch window".into()))?;
            displacements = Some(mako_engine::lf_vorgang::DisplacedAssignments {
                assignments: future,
                due_at: rule.due_at(
                    received,
                    super::eog_stammdaten::stichtag(&data.process_date)?,
                    mako_fristen::HolidayCalendar::BdewMaKo,
                ),
            });
        }
    }
    dispatch_to_identity::<GpkeSupplierChangeWorkflow, _>(state, identity, &[], move || {
        SupplierChangeCommand::SendAntwort {
            antwort,
            obligations: vec![],
            displacements,
            lfa_lieferende,
        }
    })
    .await
}

/// GPKE Teil 2 chapter 2.1.2 step 10, pp. 23–24 ties Fall b to the released application.
async fn confirmed_strom_end(
    state: &CommandsApiState,
    parent: &mako_engine::ids::ProcessIdentity,
    proposed: Option<time::Date>,
) -> Result<Option<String>, DispatchError> {
    use super::eog_stammdaten::stichtag;
    use mako_engine::{event_store::EventStore as _, ids::StreamId};
    use mako_gpke::wechselprozesse::SupplierChangeEvent;

    let key = anmeldung_meldepflicht_key(&parent.process_id.to_string())?;
    let inquiry = match current_state::<GpkeBeendigungZuordnungWorkflow>(
        state,
        &key,
        mako_gpke::BEENDIGUNG_ZUORDNUNG_WORKFLOW_NAME,
    )
    .await
    {
        Err(DispatchError::ProcessNotFound { .. }) if proposed.is_none() => return Ok(None),
        Err(DispatchError::ProcessNotFound { .. }) => {
            return Err(DispatchError::InvalidPayload(
                "lfa_lieferende requires the incumbent's release of this application".into(),
            ));
        }
        other => other?,
    };
    let mako_gpke::BeendigungZuordnungState::LfaAntwort {
        zustimmung: true,
        data,
        anmeldung_process_id,
        meldepflichten,
        antwortcode,
        zuordnungsende,
    } = inquiry.offen()
    else {
        return Err(DispatchError::InvalidPayload(
            "the incumbent has not released this assignment".into(),
        ));
    };
    let history = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &parent.process_id))
        .await?;
    let application = history
        .iter()
        .find(|e| e.event_type.as_ref() == "SupplierChangeInitiated")
        .ok_or_else(|| {
            DispatchError::InvalidPayload("missing originating supplier application".into())
        })?;
    let SupplierChangeEvent::Initiated {
        location_id,
        new_supplier,
        grid_operator,
        process_date,
        vorgangsnummer,
        pruefidentifikator,
        ..
    } = application
        .decode()
        .map_err(|e| mako_engine::error::EngineError::Deserialization(e.to_string()))?
    else {
        return Err(DispatchError::InvalidPayload(
            "expected the originating supplier application".into(),
        ));
    };
    let requested = stichtag(&process_date)?;
    if !matches!(pruefidentifikator.as_u32(), 55_001 | 55_077)
        || data.location_id != location_id
        || data.sender != grid_operator
        || meldepflichten.lfn_mp_id.as_deref() != Some(new_supplier.as_str())
        || meldepflichten.anmeldung_vorgangsnummer != vorgangsnummer
        || anmeldung_process_id != &parent.process_id.to_string()
        || stichtag(&data.process_date)? != requested
    {
        return Err(DispatchError::InvalidPayload(
            "the release does not match the originating supplier application".into(),
        ));
    }
    let effective = if pruefidentifikator.as_u32() == 55_001
        && antwortcode.as_deref() == Some("A34")
    {
        let reported = zuordnungsende.as_deref().ok_or_else(|| {
            DispatchError::InvalidPayload("A34 requires the incumbent's reported end date".into())
        })?;
        let receipt = application.received_at.ok_or_else(|| {
            DispatchError::InvalidPayload(
                "missing transport receipt of the originating application".into(),
            )
        })?;
        mako_fristen::vorlauf::strom_lfa_zuordnungsende(
            requested,
            Some(stichtag(reported)?),
            mako_fristen::berlin_date(receipt),
        )
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "the incumbent end date exceeds the supported calendar".into(),
            )
        })?
    } else {
        requested
    };
    if proposed.is_some_and(|date| date != effective) {
        return Err(DispatchError::InvalidPayload(
            "lfa_lieferende differs from the effective end of the released inquiry".into(),
        ));
    }
    Ok((effective < requested).then(|| effective.to_string().replace('-', "")))
}

/// Dispatch the NB's Neuanlage decision (`E_0608`) to `GpkeNeuanlageWorkflow`.
///
/// Called for `gpke.neuanlage.bestaetigen` and `gpke.neuanlage.ablehnen`, whose
/// body is [`mako_markt::commands::GpkeNeuanlageBeantworten`] — a key it does
/// not declare is refused. Business key = `malo_id` once the Marktlokation is
/// identified; a case the NB could not identify is refused `A07` / `A16` and
/// carries the `process_id` instead, which is what `processd` sends.
///
/// The Antwortcode is resolved inside `E_0608` and its published **Cluster**
/// selects the response PID — `A09` / `A18` ride 55602 / 55603, everything else
/// 55604 / 55605 — so a `bestaetigen` command carrying a refusal is rejected
/// rather than sent. A Bestätigung carries what the NB knows of the new
/// Marktlokation — its classification, the Produktpaket, the Messlokationen
/// and their Messstellenbetreiber (UTILMD AHB Strom 2.2 Kap. 8.4, 8.5) — and
/// one that leaves a Muss place of its column empty is refused naming it.
pub(super) async fn dispatch_neuanlage_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let mut body: mako_markt::commands::GpkeNeuanlageBeantworten =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!(
                "gpke.neuanlage.{} payload: {e}",
                if accepted { "bestaetigen" } else { "ablehnen" }
            ))
        })?;
    if accepted && states_no_lokationsdaten(&body) {
        lokationsdaten_aus_marktd(state, &mut body).await?;
    }
    let antwort = neuanlage_antwort(&body)?;
    if antwort.zustimmung != accepted {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {:?} is a{} in {}, but the command asks for a{}.",
            antwort.antwort_code,
            if antwort.zustimmung {
                " Zustimmung"
            } else {
                "n Ablehnung"
            },
            mako_pruefung::codes::EBD_NEUANLAGE,
            if accepted {
                " Bestätigung"
            } else {
                "n Ablehnung"
            },
        )));
    }

    // An Anmeldung neue Marktlokation names its MaLo-ID only „Wenn bekannt"
    // (Bedingung `[165]`), so the process the inbound 55600/55601 spawned is
    // found by its `process_id` where one is given; the `malo_id` is then the
    // Marktlokation the NB identified, which the Bestätigung names in its Muss
    // `SG5 LOC+Z16`.
    let marktlokation = body
        .malo_id
        .as_deref()
        .map(|m| extract_malo_id(&serde_json::json!({ "malo_id": m })))
        .transpose()?;
    // `SG5 LOC+Z21` DE 3225 has the format of a Marktlokations-ID (`[950]`).
    let tranche = match body.tranche.as_ref() {
        None => None,
        Some(t) => Some(Box::new(mako_gpke::NeuanlageTranche {
            tranche_id: extract_malo_id(&serde_json::json!({ "malo_id": t.tranche_id.trim() }))
                .map_err(|_| {
                    DispatchError::InvalidPayload(format!(
                        "tranche.tranche_id {:?} (SG5 LOC+Z21) is not a Marktlokations-ID",
                        t.tranche_id
                    ))
                })?,
            basis: t.basis.trim().to_owned(),
            prozent: t.prozent.clone(),
        })),
    };
    let key = body
        .process_id
        .clone()
        .or_else(|| body.malo_id.clone())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(
                "payload must contain \"malo_id\" or, for a Marktlokation the NB could \
                 not identify, \"process_id\""
                    .into(),
            )
        })?;

    // The answer is checked against its profile before anything is written —
    // the check the pre-send gate runs — so an answer whose Muss data the
    // process does not hold is refused here, naming it, rather than written as
    // a message the gate dead-letters.
    dispatch_to_process_in_version::<mako_gpke::GpkeNeuanlageWorkflow, _>(
        state,
        &key,
        mako_gpke::neuanlage::WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let cmd = mako_gpke::NeuanlageCommand::SendAntwort {
                antwort,
                marktlokation: marktlokation.clone(),
                tranche: tranche.clone(),
            };
            let out = mako_gpke::GpkeNeuanlageWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// Dispatch the Lieferant's Anmeldung neue Marktlokation — `gpke.neuanlage.anmelden`,
/// UTILMD 55600 / 55601 to the Netzbetreiber the body names.
///
/// The body is [`mako_markt::commands::GpkeNeuanlageAnmelden`]; a key it does
/// not declare is refused. The new Marktlokation has no MaLo-cache or marktd
/// record to resolve the NB from, which is why the body names him, and its
/// MaLo-ID is carried only „Wenn bekannt" (UTILMD AHB Strom 2.2 Bedingung
/// `[165]`, S. 97, 112). The NB's answer — 55602 / 55604 to a 55600, 55603 /
/// 55605 to a 55601 — restates the Anmeldung's `SG4 IDE+24` in `SG6 RFF+TN`,
/// so the process is indexed under that Vorgangsnummer
/// ([`mako_gpke::utilmd_transaction_key`]) and, where it is known, under the
/// Marktlokation. The Anmeldung is rendered and held against its profile
/// before anything is written; its answer window is the one
/// `mako_fristen::antwort` publishes for the PID — 00:00 Uhr des 61. WT nach
/// dem ÜT (GPKE Teil 2 Kap. 2.2.2).
pub(super) async fn dispatch_lf_neuanlage(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_gpke::lf_anmeldung::{NEUANLAGE_PIDS_LF, NEUANLAGE_VERBRAUCHEND_PID};
    let body: mako_markt::commands::GpkeNeuanlageAnmelden =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!("gpke.neuanlage.anmelden payload: {e}"))
        })?;
    if !NEUANLAGE_PIDS_LF.contains(&body.pid) {
        return Err(DispatchError::InvalidPayload(format!(
            "gpke.neuanlage.anmelden: pid {} is not an Anmeldung neue Marktlokation \
             (55600 verbrauchend, 55601 erzeugend)",
            body.pid
        )));
    }
    let pid = Pruefidentifikator::new(body.pid).map_err(DispatchError::InvalidPayload)?;
    let nb = rubo4e::identifiers::MarktpartnerId::new(body.nb_mp_id.trim()).map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "gpke.neuanlage.anmelden: nb_mp_id {:?} is not an MP-ID: {e}",
            body.nb_mp_id
        ))
    })?;
    let marktlokation = body
        .malo_id
        .as_deref()
        .filter(|m| !m.trim().is_empty())
        .map(|m| extract_malo_id(&serde_json::json!({ "malo_id": m.trim() })))
        .transpose()?;
    let verbrauchend = body.pid == NEUANLAGE_VERBRAUCHEND_PID;
    // The 55600 admits `ZW4` alone; the 55601's Geschäftsvorfall is a fact
    // only the Lieferant can state.
    let transaktionsgrund_ergaenzung = match body.transaktionsgrund_ergaenzung.clone() {
        Some(e) if !e.trim().is_empty() => e.trim().to_owned(),
        _ if verbrauchend => mako_gpke::lf_anmeldung::ANMELDUNG_ERGAENZUNG.to_owned(),
        _ => {
            return Err(DispatchError::InvalidPayload(
                "gpke.neuanlage.anmelden: transaktionsgrund_ergaenzung (SG4 STS+7) is Muss on \
                 the 55601 — ZW0 or ZW2 (UTILMD AHB Strom 2.2 Kap. 8.5, S. 110)"
                    .to_owned(),
            ));
        }
    };
    let kundendaten = neuanlage_kundendaten(&body).map_err(|fehlend| {
        DispatchError::InvalidPayload(format!(
            "gpke.neuanlage.anmelden: the Anmeldung {} cannot carry: {}",
            body.pid,
            fehlend.join("; ")
        ))
    })?;
    let vorgangsnummer = super::vorgangsnummer::neu("");
    let sender = MarktpartnerCode::new(state.own_mp_id(&["LF"], "")?);
    let receiver = MarktpartnerCode::new(nb.to_string());
    let vorgang_key = mako_gpke::utilmd_transaction_key(
        body.pid,
        sender.as_str(),
        receiver.as_str(),
        &vorgangsnummer,
    );
    let domain_cmd =
        LfAnmeldungCommand::InitiateNeuanlage(Box::new(mako_gpke::NeuanlageAnmeldung {
            pid,
            sender,
            receiver,
            marktlokation: marktlokation.clone(),
            process_date: body.vertragsbeginn.clone(),
            vorgangsnummer,
            bilanzkreis: body.bilanzkreis.trim().to_owned(),
            transaktionsgrund_ergaenzung,
            tranchengroesse: body.tranchengroesse.as_ref().map(|t| {
                mako_engine::payload::Tranchengroesse::Eigenschaft {
                    art: Some(t.art.clone()),
                    wert: t.wert.clone(),
                }
            }),
            kundendaten,
        }));
    let format_version = super::format_version_on(mako_fristen::berlin_date(
        state.store.business_clock().now(),
    ));
    {
        use mako_engine::workflow::Workflow as _;
        let out = GpkeLfAnmeldungWorkflow::handle(
            &mako_gpke::lf_anmeldung::LfAnmeldungState::New,
            domain_cmd.clone(),
        )
        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, &format_version, &out.outbox)?;
    }

    let window =
        mako_fristen::antwort::operator_window(body.pid, state.store.business_clock().now());
    let mut keys = vec![vorgang_key];
    keys.extend(marktlokation.map(|m| m.as_str().to_owned()));
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let process_id = spawn_process::<GpkeLfAnmeldungWorkflow>(
        &state.store,
        state.tenant_id,
        WorkflowId::new(mako_gpke::lf_anmeldung::WORKFLOW_NAME, format_version),
        domain_cmd,
        &[(
            mako_gpke::lf_anmeldung::NB_RESPONSE_WINDOW_LABEL,
            window.deadline,
        )],
        &keys,
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// The Kunde's facts an Anmeldung neue Marktlokation carries: on the 55600 the
/// Gruppenzuordnung `SG8 SEQ+Z01` (S. 104) and the Kunde des Lieferanten
/// `SG12 NAD+Z09` with his Korrespondenzanschrift `NAD+Z04` (S. 106–107), all
/// Muss; on the 55601 the Kunde alone, Kann (S. 122), and no Gruppenzuordnung.
///
/// # Errors
///
/// Every defect, named with its segment.
fn neuanlage_kundendaten(
    a: &mako_markt::commands::GpkeNeuanlageAnmelden,
) -> Result<Option<mako_gpke::lf_anmeldung::Kundendaten>, Vec<String>> {
    use super::eog_stammdaten::{anschrift_elemente, c080, nad, name_of};
    use edi_energy::utilmd_codes::nad as q;
    let verbrauchend = a.pid == mako_gpke::lf_anmeldung::NEUANLAGE_VERBRAUCHEND_PID;
    let mut fehlend = Vec::new();
    if verbrauchend && a.haushaltskunde.is_none() {
        fehlend.push("haushaltskunde (SG8 SEQ+Z01 CCI+++Z15/Z18)".to_owned());
    }
    if !verbrauchend && a.haushaltskunde.is_some() {
        fehlend.push("haushaltskunde (SG8 SEQ+Z01) is listed on the 55600 only".to_owned());
    }
    let Some(kunde) = a.kunde.as_ref() else {
        if verbrauchend {
            fehlend.push("kunde (SG12 NAD+Z09/Z04)".to_owned());
            return Err(fehlend);
        }
        return if fehlend.is_empty() {
            Ok(None)
        } else {
            Err(fehlend)
        };
    };
    fehlend.extend(
        kunde
            .anmeldung_maengel()
            .into_iter()
            .map(|f| format!("kunde (SG12 NAD+Z09/Z04): {f}")),
    );
    if !fehlend.is_empty() {
        return Err(fehlend);
    }
    let (Some((parts, format)), Some(adresse)) = (
        name_of(kunde),
        kunde.anschrift.as_ref().and_then(anschrift_elemente),
    ) else {
        return Err(vec![
            "kunde (SG12 NAD+Z09/Z04): name and anschrift do not fill the NAD".to_owned(),
        ]);
    };
    let name = c080(&parts, format);
    let mut stammdaten = mako_engine::payload::Stammdaten::default();
    stammdaten
        .sg12
        .push(nad(q::KUNDE_DES_LF, vec![], name.clone(), None));
    stammdaten.sg12.push(nad(
        q::KORRESPONDENZANSCHRIFT_KUNDE,
        vec![],
        name,
        Some(&adresse),
    ));
    Ok(Some(mako_gpke::lf_anmeldung::Kundendaten {
        haushaltskunde: a.haushaltskunde.unwrap_or(false),
        enfg_grundlage: String::new(),
        enfg_grund: None,
        stammdaten,
    }))
}

/// Whether a Bestätigung body names the identified Marktlokation and states
/// none of what the NB knows of it — the body `processd`'s automatic
/// Bestätigung posts.
fn states_no_lokationsdaten(body: &mako_markt::commands::GpkeNeuanlageBeantworten) -> bool {
    body.malo_id
        .as_deref()
        .is_some_and(|m| !m.trim().is_empty())
        && body.transaktionsgrund_ergaenzung.is_none()
        && body.malo_msb.is_none()
        && body.messlokationen.is_empty()
}

/// Fill a Bestätigung's Lokationsdaten from the NB's record of the identified
/// Marktlokation in marktd, on the Anmeldung's Vertragsbeginn: its
/// Messlokationen with their Messstellenbetreiber (`SG5 LOC+Z17`, `SG8
/// SEQ+ZF3`), the Marktlokation's MSB (`SG8 SEQ+Z98`) and, on a 55602, the
/// classification that follows from them — `ZW7` „Gemessene Marktlokation"
/// where marktd assigns a Messlokation, `ZW6` „Pauschale Marktlokation" where
/// it assigns none (UTILMD AHB Strom 2.2 Kap. 8.4, S. 97, 100, 105; Kap. 8.5,
/// S. 113, 119). A 55603 restates the Anmeldung's Geschäftsvorfall instead.
///
/// # Errors
///
/// [`DispatchError::MarktdUnavailable`] without a marktd that answers,
/// [`DispatchError::StammdatenUnvollstaendig`] naming every fact marktd does
/// not hold, and the lookup's errors when no Neuanlage process is found.
async fn lokationsdaten_aus_marktd(
    state: &CommandsApiState,
    body: &mut mako_markt::commands::GpkeNeuanlageBeantworten,
) -> Result<(), DispatchError> {
    let malo_id = body.malo_id.clone().unwrap_or_default();
    let key = body.process_id.clone().unwrap_or_else(|| malo_id.clone());
    let current = super::current_state::<mako_gpke::GpkeNeuanlageWorkflow>(
        state,
        &key,
        mako_gpke::neuanlage::WORKFLOW_NAME,
    )
    .await?;
    // A process with no Anmeldung behind it is the workflow's refusal to give.
    let Some(data) = current.data() else {
        return Ok(());
    };
    let stichtag = super::eog_stammdaten::stichtag(&data.process_date)?;
    let sd = super::eog_stammdaten::lesen(state, &malo_id, stichtag).await?;
    let mut f = super::eog_stammdaten::Fehlend::default();
    let msb = |(mp_id, rolle, grundlage, gmsb_mp_id): (String, &str, &str, String)| {
        mako_markt::commands::AntwortMsb {
            mp_id,
            rolle: rolle.to_owned(),
            grundlage: grundlage.to_owned(),
            gmsb_mp_id,
        }
    };
    body.messlokationen = sd
        .messlokationen
        .iter()
        .filter_map(|melo| {
            super::eog_stammdaten::msb_codes(melo, &mut f, true).map(|m| {
                mako_markt::commands::AntwortMesslokation {
                    melo_id: melo.melo_id.clone(),
                    msb: msb(m),
                }
            })
        })
        .collect();
    if !sd.messlokationen.is_empty() {
        body.malo_msb = super::eog_stammdaten::gemeinsamer_msb(&sd.messlokationen, &mut f).map(msb);
    }
    if data.pruefidentifikator.as_u32() == mako_gpke::lf_anmeldung::NEUANLAGE_VERBRAUCHEND_PID {
        body.transaktionsgrund_ergaenzung = Some(
            if sd.messlokationen.is_empty() {
                edi_energy::utilmd_codes::ergaenzung::PAUSCHALE_MALO
            } else {
                edi_energy::utilmd_codes::ergaenzung::GEMESSENE_MALO
            }
            .to_owned(),
        );
    }
    f.refuse(&malo_id)
}

/// Resolve the Neuanlage answer in the NB's E_0608 decision tree.
fn neuanlage_antwort(
    body: &mako_markt::commands::GpkeNeuanlageBeantworten,
) -> Result<mako_gpke::LfAntwort, DispatchError> {
    let ebd = mako_pruefung::codes::EBD_NEUANLAGE;
    if body
        .antwort_codeliste
        .as_deref()
        .is_some_and(|tree| tree != ebd)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "a Neuanlage answer requires {ebd}"
        )));
    }
    let entry = mako_pruefung::codes::lookup(ebd, &body.antwort_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {:?} is not published by {ebd}. Only codes from that \
             Entscheidungsbaum's Codeliste are admissible.",
            body.antwort_code
        ))
    })?;
    let zustimmung = entry.ist_zustimmung().ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {:?} belongs to {ebd}, whose Cluster is \"{}\" — not the \
             Zustimmung/Ablehnung pair this answer's PID is derived from.",
            body.antwort_code,
            entry.cluster.label(),
        ))
    })?;
    let msb = |m: &mako_markt::commands::AntwortMsb| mako_gpke::ZugeordneterMsb {
        mp_id: m.mp_id.clone(),
        rolle: m.rolle.clone(),
        grundlage: m.grundlage.clone(),
        gmsb_mp_id: m.gmsb_mp_id.clone(),
    };
    let nonempty = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
    Ok(mako_gpke::LfAntwort {
        tranche: None,
        antwort_code: body.antwort_code.clone(),
        ebd: Some(ebd.to_owned()),
        zustimmung,
        bemerkung: nonempty(&body.bemerkung),
        bilanzkreis: None,
        termin: None,
        malo_art: nonempty(&body.transaktionsgrund_ergaenzung),
        geplantes_produktpaket: nonempty(&body.geplantes_produktpaket),
        malo_msb: body.malo_msb.as_ref().map(msb),
        messlokationen: body
            .messlokationen
            .iter()
            .map(|m| mako_gpke::AntwortMesslokation {
                melo_id: m.melo_id.clone(),
                msb: msb(&m.msb),
            })
            .collect(),
    })
}

/// Dispatch the NB's Bearbeitungsstand on Abrechnungsdaten.
///
/// Called for `gpke.abrechnungsdaten.bearbeitungsstand`. The trees are not on
/// the Zustimmung/Ablehnung axis — their clusters say whether a
/// Stammdatenänderung follows — so there is one command and one answer PID
/// (IFTSTA 21047), and the cluster is read from the catalogue rather than taken
/// from the caller. `codeliste` names the tree: `E_0595` (the default, to a LF —
/// only its UTILMD Stammdaten-Clearing branch), or `E_0618` / `E_0613` to a ÜNB
/// (IFTSTA AHB 2.1 Kap. 7.7, S. 62); the workflow admits it for the PID.
pub(super) async fn dispatch_abrechnungsdaten_bearbeitungsstand(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let ebd = payload
        .get("codeliste")
        .and_then(|v| v.as_str())
        .unwrap_or(mako_pruefung::codes::EBD_BESTELLUNG)
        .to_owned();
    let ebd = ebd.as_str();
    let antwort_code = payload
        .get("antwort_code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "payload must contain \"antwort_code\" — {ebd} states the Bearbeitungsstand"
            ))
        })?
        .to_owned();
    // Prüfschritt 10 splits `E_0595`: the ORDERS branch answers PID 55555, the
    // UTILMD Stammdaten-Clearing branch these three. Only the latter's codes may
    // ride the IFTSTA 21047 this command sends.
    if ebd == mako_pruefung::codes::EBD_BESTELLUNG
        && !mako_pruefung::codes::E_0595_CLEARING_CODES.contains(&antwort_code.as_str())
    {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is not in the {ebd} Stammdaten-Clearing branch \
             (Prüfschritt 210 ff.), which is what 55156/55220/55673 are answered from"
        )));
    }
    let entry = mako_pruefung::codes::lookup(ebd, &antwort_code).ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "{ebd} does not publish Antwortcode {antwort_code:?}"
        ))
    })?;
    let sendet_stammdatenaenderung = entry.sendet_stammdatenaenderung().ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} is clustered \"{}\", which does not say whether a \
             Stammdatenänderung follows",
            entry.cluster.label(),
        ))
    })?;
    let bemerkung = payload
        .get("bemerkung")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    if entry.braucht_bemerkung && bemerkung.is_none() {
        return Err(DispatchError::InvalidPayload(format!(
            "Antwortcode {antwort_code:?} requires a free-text Bemerkung"
        )));
    }
    let malo_id = extract_malo_id(payload)?;
    let codeliste = ebd.to_owned();

    let cmd = mako_gpke::AbrechnungsdatenCommand::SendBearbeitungsstand {
        antwort_code,
        codeliste,
        sendet_stammdatenaenderung,
        bemerkung,
    };
    dispatch_to_process_in_version::<mako_gpke::GpkeAbrechnungsdatenWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_gpke::abrechnungsdaten::WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let out = mako_gpke::GpkeAbrechnungsdatenWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

/// Dispatch `LfAnmeldungCommand::Activate` to an existing `GpkeLfAnmeldungWorkflow`
/// process looked up by `malo_id`.
///
/// Called for `gpke.lieferbeginn.aktivieren`.
pub(super) async fn dispatch_lf_activate(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;

    dispatch_to_process::<GpkeLfAnmeldungWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_gpke::lf_anmeldung::WORKFLOW_NAME,
        || LfAnmeldungCommand::Activate,
    )
    .await
}

/// Record a field-service outcome on the addressed NB-side order.
pub(super) async fn dispatch_gpke_sperrung_ausfuehrung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    durchgefuehrt: bool,
) -> Result<DispatchOutcome, DispatchError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FieldReport {
        malo_id: rubo4e::identifiers::MaloId,
        process_id: mako_engine::ids::ProcessId,
        lf_mp_id: rubo4e::identifiers::MarktpartnerId,
        auftragsstatus_qualifier: String,
        auftragsstatus_code: String,
        pruefschritt_code: String,
        #[serde(default, with = "time::serde::rfc3339::option")]
        fertigstellung: Option<time::OffsetDateTime>,
        note: Option<String>,
        reason: Option<String>,
    }
    let report: FieldReport = serde_json::from_value(payload.clone())
        .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
    let expected_status = if durchgefuehrt { "Z14" } else { "Z13" };
    if report.auftragsstatus_code != expected_status
        || (durchgefuehrt && report.fertigstellung.is_none())
        || report
            .fertigstellung
            .is_some_and(|at| !durchgefuehrt || at > state.store.business_clock().now())
    {
        return Err(DispatchError::InvalidPayload("the field outcome requires its matching status and a past completion instant on success".into()));
    }
    let outcome = match report.fertigstellung {
        Some(completed_at) => mako_gpke::sperrung::FieldOutcome::Executed {
            completed_at,
            code: report.pruefschritt_code,
            note: report.note,
        },
        None => mako_gpke::sperrung::FieldOutcome::Failed {
            code: report.pruefschritt_code,
            reason: report
                .reason
                .filter(|r| !r.trim().is_empty())
                .ok_or_else(|| {
                    DispatchError::InvalidPayload("a failed field outcome requires a reason".into())
                })?,
        },
    };
    let nb = state
        .parties
        .mp_id_for_role("NB")
        .ok_or_else(|| DispatchError::InvalidPayload("a configured Strom NB is required".into()))?;
    let identity = find_correlated_identity(
        state,
        report.malo_id.as_ref(),
        SPERRUNG_WORKFLOW_NAME,
        Some(report.process_id),
    )
    .await?;
    dispatch_to_identity_in_version::<GpkeSperrungWorkflow, _>(
        state,
        identity,
        move |current, _| {
            let order = current.sperrung_data().ok_or_else(|| {
                DispatchError::InvalidPayload("missing original supplier order".into())
            })?;
            let operation = match order.pruefidentifikator.as_u32() {
                17115 => "Z37",
                17117 => "Z38",
                _ => {
                    return Err(DispatchError::InvalidPayload(
                        "unsupported physical order".into(),
                    ));
                }
            };
            if order.receiver.as_str() != nb
                || order.sender.as_str() != report.lf_mp_id.as_ref()
                || order.location_id.as_str() != report.malo_id.as_ref()
                || operation != report.auftragsstatus_qualifier
            {
                return Err(DispatchError::MarketReferenceMismatch {
                    ambiguous: false,
                    candidates: vec![],
                });
            }
            if !outcome.applies_to(order.pruefidentifikator.as_u32()) {
                return Err(DispatchError::InvalidPayload(
                    "the EBD code does not match the reported operation and outcome".into(),
                ));
            }
            if report.fertigstellung.is_some_and(|at| {
                crate::adapters::parse_dtm_datetime(&order.document_date, Some("303"))
                    .is_none_or(|issued| at < issued)
            }) {
                return Err(DispatchError::InvalidPayload(
                    "field completion predates the original order or lacks its issue time".into(),
                ));
            }
            Ok(SperrungCommand::RecordFieldOutcome { outcome })
        },
    )
    .await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplierOrderBody {
    order_id: Option<mako_engine::ids::SupplierOrderId>,
    malo_id: rubo4e::identifiers::MaloId,
    lf_mp_id: Option<rubo4e::identifiers::MarktpartnerId>,
    contact: mako_engine::partner::ContactPerson,
    earliest_start: Option<String>,
    court_appointment: Option<String>,
    restoration_hours: Option<mako_engine::payload::RestorationHours>,
}

fn issuing_strom_lf(state: &CommandsApiState) -> Result<&str, DispatchError> {
    let own = ROLLE
        .try_with(|role| state.parties.mp_id_for_role(role))
        .unwrap_or_else(|_| state.parties.mp_id_for_role("LF"));
    own.filter(|id| {
        state.parties.sparte_of(id) == Some(crate::party_registry::RoleSparte::Strom)
            && state.parties.ahb_rolle(id) == Some("LF")
    })
    .ok_or_else(|| {
        DispatchError::InvalidPayload("the supplier order requires a configured Strom LF".into())
    })
}

fn supplier_order_key(
    lf: &str,
    id: mako_engine::ids::SupplierOrderId,
) -> Result<String, DispatchError> {
    if id.as_uuid().get_version_num() != 4 {
        return Err(DispatchError::InvalidPayload(
            "order_id must be a UUID v4".into(),
        ));
    }
    Ok(format!("supplier-order:{lf}:{id}"))
}

impl SupplierOrderBody {
    fn timing(&self, pid: u32) -> Result<mako_engine::payload::SupplierOrderTiming, DispatchError> {
        use mako_engine::payload::SupplierOrderTiming;
        let requested = (
            pid,
            self.earliest_start.as_deref(),
            self.court_appointment.as_deref(),
            self.restoration_hours,
        );
        let (stamp, court_fixed) = match requested {
            (17115, Some(start), None, None) => (start, false),
            (17115, None, Some(fixed), None) => (fixed, true),
            (17117, None, None, Some(hours)) => return Ok(SupplierOrderTiming::Restore(hours)),
            _ => {
                return Err(DispatchError::InvalidPayload(
                    "17115 requires exactly one earliest_start or court_appointment; \
                     17117 requires restoration_hours"
                        .into(),
                ));
            }
        };
        let at = time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
            .map_err(|_| {
                DispatchError::InvalidPayload(
                    "suspension time must be RFC 3339 with an offset".into(),
                )
            })?;
        if at.second() != 0 || at.nanosecond() != 0 {
            return Err(DispatchError::InvalidPayload(
                "suspension time must be an exact minute".into(),
            ));
        }
        Ok(if court_fixed {
            SupplierOrderTiming::CourtAppointment(at)
        } else {
            SupplierOrderTiming::EarliestStart(at)
        })
    }
}

fn check_supplier_lead_time(
    timing: mako_engine::payload::SupplierOrderTiming,
    sent_at: time::OffsetDateTime,
) -> Result<(), DispatchError> {
    use mako_engine::payload::SupplierOrderTiming;
    use mako_fristen::vorlauf::{VorlaufVerdict, vorlauf};
    let (at, rule, field) = match timing {
        SupplierOrderTiming::EarliestStart(at) => {
            (at, vorlauf("gpke.sperrauftrag"), "earliest_start")
        }
        SupplierOrderTiming::CourtAppointment(at) => (
            at,
            vorlauf("gpke.sperrauftrag.termingebunden"),
            "court_appointment",
        ),
        SupplierOrderTiming::Restore(_) => return Ok(()),
    };
    let rule =
        rule.ok_or_else(|| DispatchError::InvalidPayload("no suspension lead-time rule".into()))?;
    match rule.shape.check(
        mako_fristen::berlin_date(sent_at),
        mako_fristen::berlin_date(at),
        mako_fristen::HolidayCalendar::BdewMaKo,
    ) {
        VorlaufVerdict::Ok => Ok(()),
        VorlaufVerdict::TooLate {
            earliest_possible, ..
        } => Err(DispatchError::InsufficientLeadTime {
            field,
            earliest_possible,
            source: rule.source,
        }),
        _ => Err(DispatchError::InvalidPayload(
            "suspension lead-time window cannot be calculated".into(),
        )),
    }
}

/// Spawn an LF-initiated Sperrauftrag (17115) or Entsperrauftrag (17117).
///
/// **Role: LF.** The Lieferant instructs the Netzbetreiber to disconnect or
/// reconnect a delivery point (typically after a dunning escalation reaches
/// Mahnstufe 3 in `accountingd`). The NB answers with ORDRSP 19116/19117 and
/// later reports execution via IFTSTA 21039 — both routed back to this process
/// by `PidRouter`.
///
/// Deadline: the ORDRSP window GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2 Prozessschritt 2
/// publishes — „spätester ÜT ist der 1. WT nach dem ÜT" — resolved through
/// [`mako_fristen::antwort::operator_window`]. The AHBs themselves state no
/// deadline for 17115/17117; the Festlegung does, and it is a Werktag, not 24
/// wall-clock hours.
pub(super) async fn dispatch_gpke_sperrung_lf_beauftragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid_code: u32,
) -> Result<DispatchOutcome, DispatchError> {
    if !SPERRUNG_LF_ANFRAGE_PIDS.contains(&pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "unsupported Sperrung PID {pid_code}; expected 17115 or 17117"
        )));
    }

    let body: SupplierOrderBody = serde_json::from_value(payload.clone())
        .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
    let malo_id = MaLo::new(body.malo_id.as_ref());
    let sent_at = state.store.business_clock().now();
    let order_id = body.order_id.unwrap_or_default();
    let message_ref = MessageRef::new(order_id.as_uuid().simple().to_string());

    use crate::orchestrator::market_reference::{supplier_order, suspension_status_key};
    let lf = issuing_strom_lf(state)?;
    if body
        .lf_mp_id
        .as_ref()
        .is_some_and(|expected| expected.as_ref() != lf)
    {
        return Err(DispatchError::InvalidPayload(
            "lf_mp_id does not match the configured Strom LF".into(),
        ));
    }
    let order_key = supplier_order_key(lf, order_id)?;
    let _order_guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&order_key)
        .await;
    let timing = body.timing(pid_code)?;
    let instruction = mako_engine::payload::SupplierInstruction {
        contact: body.contact,
        timing,
    };
    match state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &order_key)
        .await?
        .as_slice()
    {
        [] => {}
        [identity] if identity.workflow_id.name.as_ref() == SPERRUNG_LF_WORKFLOW_NAME => {
            let process = mako_engine::process::Process::<GpkeSperrungLfWorkflow, _>::from_identity(
                Arc::clone(&state.store),
                identity.clone(),
            );
            let current = process.state().await?;
            if current.auftrag_data().is_some_and(|o| {
                o.lf_mp_id.as_str() == lf
                    && o.location_id == malo_id
                    && o.pruefidentifikator.as_u32() == pid_code
                    && o.instruction == (&instruction).into()
                    && o.message_ref == message_ref
            }) {
                return Ok(DispatchOutcome::Spawned {
                    process_id: identity.process_id,
                });
            }
            return Err(DispatchError::InvalidPayload(
                "order_id is already registered with different commissioning facts".into(),
            ));
        }
        identities => {
            return Err(DispatchError::AmbiguousProcess {
                business_key: order_key,
                count: identities.len(),
            });
        }
    }
    check_supplier_lead_time(timing, sent_at)?;

    // Resolve the NB MP-ID from the MaLo cache — the LF addresses its own grid operator.
    let malo_record = state
        .malo_cache
        .get(malo_id.as_str())
        .await
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string())))?
        .ok_or_else(|| DispatchError::MaloNotFound(malo_id.to_string()))?;

    let mut operator = None;
    for assignment in &malo_record
        .data_market_location
        .data_market_location_network_operators
    {
        let instant = |value: &str| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                .map_err(|_| {
                    DispatchError::InvalidPayload(format!(
                        "invalid NB assignment timestamp for MaLo {malo_id}"
                    ))
                })
        };
        let from = instant(&assignment.execution_time_from)?;
        let until = assignment
            .execution_time_until
            .as_deref()
            .map(instant)
            .transpose()?;
        if from <= sent_at && until.is_none_or(|end| sent_at < end) {
            let nb = &assignment.market_partner_id;
            if operator.replace(nb).is_some_and(|previous| previous != nb) {
                return Err(DispatchError::InvalidPayload(format!(
                    "MaLo {malo_id} has overlapping assignments to different NBs"
                )));
            }
        }
    }
    let nb_mp_id = operator
        .map(|nb| MarktpartnerCode::new(nb.to_string()))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("MaLo {malo_id} has no active NB assignment"))
        })?;

    let original = supplier_order(lf, nb_mp_id.as_str(), message_ref.as_str(), pid_code);
    if !original.is_valid() {
        return Err(DispatchError::InvalidPayload(
            "invalid addressed supplier order".into(),
        ));
    }
    let status_key = suspension_status_key(lf, nb_mp_id.as_str(), malo_id.as_str(), pid_code);
    let domain_cmd = SperrungLfCommand::InitiateSperrung {
        issued_at: sent_at
            .replace_second(0)
            .expect("zero seconds")
            .replace_nanosecond(0)
            .expect("zero nanoseconds"),
        lf_mp_id: MarktpartnerCode::new(lf),
        instruction,
        nb_mp_id,
        location_id: malo_id.clone(),
        message_ref: message_ref.clone(),
    };

    let workflow_id = WorkflowId::new(SPERRUNG_LF_WORKFLOW_NAME, latest_format_version());
    let output = <GpkeSperrungLfWorkflow as mako_engine::workflow::Workflow>::handle(
        &Default::default(),
        domain_cmd.clone(),
    )
    .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &workflow_id.format_version,
        &output.outbox,
    )?;

    // Duplicate guard — only a Sperrung still awaiting the NB blocks. An
    // executed one (`Ausgefuehrt`) is terminal, so the Entsperrung that follows
    // — which reuses this workflow — goes through. See `find_occupying_process`.
    let occupancy = find_occupying_process::<GpkeSperrungLfWorkflow>(
        state,
        malo_id.as_str(),
        SPERRUNG_LF_WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id = %malo_id,
            process_id = %dup_id,
            pid = pid_code,
            "gpke.sperrung.beauftragen refused: active Sperrung process already exists for this MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    // The NB's ORDRSP window is a Werktag deadline, not 24 wall-clock hours:
    // „Unverzüglich, jedoch spätester ÜT ist der 1. WT nach dem ÜT" (GPKE Teil 2
    // Kap. 3.5.1.2 / 3.5.2.2 Prozessschritt 2). A flat 24 h expires on a Saturday
    // for a Friday Sperrauftrag and leaves a Monday-evening one unflagged until
    // Tuesday night.
    let window = mako_fristen::antwort::operator_window(pid_code, sent_at);
    if !window.is_regulatory {
        tracing::warn!(
            pid = pid_code,
            due_at = %window.deadline,
            "no published Antwortfrist for this Sperrung PID — the ORDRSP window is \
             an operating convention, not a regulatory deadline",
        );
    }
    let process_id = spawn_process::<GpkeSperrungLfWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(SPERRUNG_LF_ANTWORT_WINDOW_LABEL, window.deadline)],
        &[malo_id.as_str(), &original.key(""), &status_key, &order_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Cancel a pending LF-initiated Sperrauftrag via ORDCHG 39000.
///
/// **Role: LF.** Valid while the process is in `AuftragGesendet` or
/// `OrdrsepBestaetigt` — i.e. until the NB has physically executed. The NB
/// answers with ORDRSP 19128 (Bestätigung) or 19129 (Ablehnung).
///
/// Typical trigger: the customer pays before the disconnection is carried out.
pub(super) async fn dispatch_gpke_sperrung_lf_stornieren(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let message_ref = MessageRef::new(uuid::Uuid::new_v4().simple().to_string());

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cancellation {
        order_id: Option<mako_engine::ids::SupplierOrderId>,
        malo_id: String,
        lf_mp_id: Option<rubo4e::identifiers::MarktpartnerId>,
        process_id: Option<mako_engine::ids::ProcessId>,
        #[serde(default, deserialize_with = "super::present_reference")]
        market_reference: Option<mako_service::market_reference::MarketReference>,
    }
    let body: Cancellation = serde_json::from_value(payload.clone())
        .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
    let own = issuing_strom_lf(state)?;
    if body.lf_mp_id.as_ref().is_some_and(|id| id.as_ref() != own) {
        return Err(DispatchError::InvalidPayload(
            "lf_mp_id does not match the configured Strom LF".into(),
        ));
    }
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(malo_id.as_str())
        .await;
    let identity = if let Some(id) = body.order_id {
        let key = supplier_order_key(own, id)?;
        find_correlated_identity(state, &key, SPERRUNG_LF_WORKFLOW_NAME, body.process_id).await?
    } else if let Some(id) = body.process_id {
        use mako_engine::event_store::EventStore as _;
        // The MaLo occupancy index retires finished orders. Its stream remains addressable.
        let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &id);
        let history = state.store.load(&stream).await?;
        let first = history
            .first()
            .filter(|e| e.workflow_id.name.as_ref() == SPERRUNG_LF_WORKFLOW_NAME)
            .ok_or_else(|| DispatchError::ProcessNotFound {
                business_key: id.to_string(),
                workflow_name: SPERRUNG_LF_WORKFLOW_NAME,
            })?;
        mako_engine::ids::ProcessIdentity::new(id, state.tenant_id, first.workflow_id.clone())
    } else {
        super::msb_antworten::select_addressed_order::<GpkeSperrungLfWorkflow>(
            state,
            &body.malo_id,
            SPERRUNG_LF_WORKFLOW_NAME,
            own,
            body.market_reference.as_ref(),
            |current| {
                use mako_gpke::SperrungLfState;
                let (SperrungLfState::AuftragGesendet(order)
                | SperrungLfState::OrdrsepBestaetigt(order)) = current.offen()
                else {
                    return None;
                };
                Some(crate::orchestrator::market_reference::supplier_order(
                    order.lf_mp_id.as_str(),
                    order.nb_mp_id.as_str(),
                    order.message_ref.as_str(),
                    order.pruefidentifikator.as_u32(),
                ))
            },
        )
        .await?
    };
    let process = mako_engine::process::Process::<
        GpkeSperrungLfWorkflow,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity.clone());
    let current = process.state().await?;
    let order = current.auftrag_data().ok_or_else(|| {
        DispatchError::InvalidPayload("cannot cancel a process without a supplier order".into())
    })?;
    let reference = crate::orchestrator::market_reference::supplier_order(
        order.lf_mp_id.as_str(),
        order.nb_mp_id.as_str(),
        order.message_ref.as_str(),
        order.pruefidentifikator.as_u32(),
    );
    if reference.sender.id != own
        || order.location_id != malo_id
        || body
            .market_reference
            .as_ref()
            .is_some_and(|expected| *expected != reference)
    {
        return Err(DispatchError::MarketReferenceMismatch {
            ambiguous: false,
            candidates: Vec::new(),
        });
    }
    use mako_gpke::SperrungLfState;
    if order.pruefidentifikator.as_u32() == 17115 {
        let outcome = match current.offen() {
            SperrungLfState::Ausgefuehrt(_) => Some((
                "suspension_executed",
                "The NB reported successful suspension",
            )),
            SperrungLfState::StornoBestaetigt(_)
            | SperrungLfState::OrdrsepAbgelehnt { .. }
            | SperrungLfState::ExecutionRefused(_)
            | SperrungLfState::ExecutionFailed(_) => Some((
                "suspension_not_executed",
                "The NB rejected, cancelled or unsuccessfully completed this suspension order",
            )),
            SperrungLfState::StornierungGesendet(_) | SperrungLfState::StornoAbgelehnt(_) => {
                Some((
                    "suspension_outcome_pending",
                    "The order is awaiting its final outcome",
                ))
            }
            _ => None,
        };
        if let Some((code, detail)) = outcome {
            return Err(DispatchError::SuspensionOutcome { code, detail });
        }
    }
    let key = crate::orchestrator::market_reference::suspension_cancellation_key(
        order.lf_mp_id.as_str(),
        order.nb_mp_id.as_str(),
        message_ref.as_str(),
        order.pruefidentifikator.as_u32(),
    );
    let cmd = SperrungLfCommand::SendStornierung { message_ref };
    let output =
        <GpkeSperrungLfWorkflow as mako_engine::workflow::Workflow>::handle(&current, cmd.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &identity.workflow_id.format_version,
        &output.outbox,
    )?;
    dispatch_to_identity::<GpkeSperrungLfWorkflow, _>(state, identity, &[&key], move || cmd).await
}

// ── EoG (Ersatz-/Grundversorgung, §36/§38 EnWG) ───────────────────────────────

pub(super) fn cmd_gpke_eog_anmelden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_eog_anmelden(s, p))
}

pub(super) fn cmd_gpke_eog_bestaetigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_eog_antwort(s, p, true))
}

pub(super) fn cmd_gpke_eog_ablehnen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_eog_antwort(s, p, false))
}

/// Dispatch the NB's UTILMD 55013 Anmeldung / Zuordnung EOG (§36/§38 EnWG).
///
/// Called for `gpke.eog.anmelden` — typically by the `processd` gap-closure
/// automation after `de.mako.markt.versorgung.gap-detected`, or manually by the
/// operator. GPKE Teil 2 Kap. 2.3: the Zuordnung is sent "unverzüglich" and
/// may be retroactive.
///
/// The process is keyed by [`mako_gpke::eog_nb_anfrage_key`], not the bare
/// Marktlokation: on a deployment that is NB and LF at once the 55013 returns
/// through the loopback and opens the E/G's own process on that Marktlokation,
/// under the same workflow name.
///
/// The 55013 carries the Marktlokation's Stammdaten — its Messlokationen, the
/// `SG8 SEQ+Z98`/`ZF3` groups and the `SG12` Anschriften. They are read from
/// marktd for the Zuordnungsbeginn ([`super::eog_stammdaten`]); a fact marktd
/// does not hold refuses the command naming it, and so does a marktd that does
/// not answer. The Transaktionsgrundergänzung follows from the same record:
/// `ZW7` when marktd assigns the Marktlokation a Messlokation, `ZW6` when it
/// assigns none. Before the spawn the 55013 is rendered and checked against
/// its AHB profile, the check the pre-send gate runs.
///
/// ## Payload — [`mako_markt::commands::GpkeEogAnmelden`]
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID |
/// | `gv_mp_id` | string | MP-ID of the Grundversorger (§36 Abs. 2 Feststellung) |
/// | `process_date` | string | Zuordnungsbeginn, ISO-8601 or `YYYYMMDD` (retroactive allowed) |
/// | `transaktionsgrund` | string | SG4 STS DE9013 (Z02/Z36/Z37/Z39/ZC6/ZC7/ZT6/ZT7/E06/ZZD) |
///
/// Any other key is refused.
pub(super) async fn dispatch_gpke_eog_anmelden(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: mako_markt::commands::GpkeEogAnmelden =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!("gpke.eog.anmelden payload: {e}"))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let transaktionsgrund = body.transaktionsgrund.trim().to_owned();
    let stichtag = super::eog_stammdaten::stichtag(&body.process_date)?;

    let stammdaten = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
    let now = state.store.business_clock().now();
    let issue_date = mako_fristen::berlin_date(now);
    let version = super::format_version_on(issue_date);
    let eog = super::eog_stammdaten::strom_55013(&stammdaten, &transaktionsgrund, issue_date)?;

    let pid = Pruefidentifikator::new(mako_gpke::EOG_ANMELDUNG_PID)
        .map_err(DispatchError::InvalidPayload)?;
    // `SG4 IDE+24` must be unique per outbound Vorgang, and the E/G's answer
    // names it in `SG6 RFF+TN` — the only key that answer carries.
    let vorgangsnummer = super::vorgangsnummer::neu("");
    let nb = state.own_mp_id(&["NB"], "")?;
    let vorgang_key = mako_gpke::eog_nb_vorgang_key(&nb, &body.gv_mp_id, &vorgangsnummer);
    let domain_cmd = mako_gpke::EogCommand::Anmelden {
        pid,
        sender: MarktpartnerCode::new(nb),
        receiver: MarktpartnerCode::new(body.gv_mp_id),
        location_id: malo_id.clone(),
        process_date: body.process_date,
        transaktionsgrund,
        transaktionsgrund_ergaenzung: eog.ergaenzung.to_owned(),
        haushaltskunde: eog.haushaltskunde,
        stammdaten: eog.stammdaten,
        vorgangsnummer,
    };
    {
        use mako_engine::workflow::Workflow as _;
        let out = GpkeEogWorkflow::handle(&mako_gpke::EogState::New, domain_cmd.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        super::eog_stammdaten::refuse_what_the_gate_refuses(state, &version, &out.outbox)?;
    }

    // ── Duplicate guard (workflow-scoped) ─────────────────────────────────────
    // Only a still-running EoG process this NB opened for the MaLo blocks; a
    // concurrent Lieferbeginn or Sperrung on the same MaLo is legitimate, and
    // an EoG that was rejected or ended is terminal. The NB side is keyed by
    // `eog_nb_anfrage_key`, so the E/G's own process on the MaLo — on a
    // deployment that is NB and LF at once — neither blocks it nor is found by
    // it. See `find_occupying_process`.
    let nb_key = mako_gpke::eog_nb_anfrage_key(malo_id.as_str());
    let occupancy =
        find_occupying_process::<GpkeEogWorkflow>(state, &nb_key, mako_gpke::EOG_WORKFLOW_NAME)
            .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id    = %malo_id,
            process_id = %dup_id,
            "gpke.eog.anmelden refused: an EoG process is still running for this MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    // ── Spawn process ─────────────────────────────────────────────────────────
    let workflow_id = WorkflowId::new(mako_gpke::EOG_WORKFLOW_NAME, version);
    // The E/G's published answer window (GPKE Teil 2 Kap. 2.3.2.2 Nr. 2): 15:00 Uhr
    // am ÜT, the tighter of the two the Festlegung states. On expiry the NB
    // assigns anyway with the pre-deposited default Bilanzkreis (Nr. 3) — which
    // is a reason to answer in time, not to track a looser clock.
    let deadlines: Vec<(&'static str, time::OffsetDateTime)> =
        mako_gpke::eog_antwort_due_at(mako_gpke::EOG_ANMELDUNG_PID, now)
            .map(|due_at| (mako_gpke::EOG_RESPONSE_WINDOW_LABEL, due_at))
            .into_iter()
            .collect();
    let process_id = spawn_process::<mako_gpke::GpkeEogWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &deadlines,
        &[&nb_key, &vorgang_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Dispatch the E/G's response to an inbound EoG Zuordnung (PIDs 55014/55015).
///
/// Called for `gpke.eog.bestaetigen` (→ 55014) and `gpke.eog.ablehnen`
/// (→ 55015, requires `reason` — EBD E_0615 A02/A04/A05).
///
/// The Bestätigung 55014 carries, beside `STS+E01`, the Anmeldung's
/// Transaktionsgrund, `SG6 RFF+TN`, the Produktpaket `SG8 SEQ+Z79` with the
/// Bilanzkreis, `SEQ+Z01` with the Gruppenzuordnung and the Versorgungsart,
/// `SEQ+Z75` with the Grundlage nach EnFG and the `SG12` Kunde des LF with his
/// Korrespondenzanschrift (UTILMD AHB Strom 2.2 Kap. 8.6, S. 125–140). The
/// Gruppenzuordnung and the Kunde come from marktd's record of the
/// Marktlokation on the Zuordnungsbeginn ([`super::eog_stammdaten::strom_55014`]);
/// the rest are the E/G's own facts, which the command states. A missing one
/// refuses the command naming it, and the 55014 is held against its profile
/// before it is written.
///
/// ## Payload fields
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID identifying the process |
/// | `versorgungsart` | string | `SG10 CCI+Z36`: `ZC9`/`ZD0`/`ZE3` — Bestätigung |
/// | `bilanzkreis` | string | EIC of the Bilanzkreis, `SG8 SEQ+Z79` — Bestätigung |
/// | `enfg_grundlage` | string | `SG10 CCI+Z61`: `ZF9`/`ZG0`/`ZG1` — Bestätigung |
/// | `enfg_grund` | string | `SG10 CAV` `ZU5`…`ZV3` — beside `ZF9` only (`[463]`) |
/// | `reason` | string | Ablehnung |
pub(super) async fn dispatch_gpke_eog_antwort(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    accepted: bool,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    let versorgungsart = match text("versorgungsart") {
        Some(code) => Some(mako_gpke::Versorgungsart::from_code(&code).ok_or_else(|| {
            DispatchError::InvalidPayload(format!(
                "invalid \"versorgungsart\" {code:?} — SG10 CCI+Z36 DE 7037 publishes \
                 ZC9 (§38 Ersatzversorgung), ZD0 (§36 Grundversorgung) and ZE3 \
                 (vertragliche Ersatzbelieferung). ZZD Übergangsversorgung is a \
                 Transaktionsgrund, not a Versorgungsart.",
            ))
        })?),
        None => None,
    };
    let bilanzkreis = text("bilanzkreis");
    let reason = text("reason");
    let enfg_grundlage = text("enfg_grundlage");
    let enfg_grund = text("enfg_grund");

    if !accepted {
        return dispatch_to_process::<mako_gpke::GpkeEogWorkflow, _>(
            state,
            malo_id.as_str(),
            mako_gpke::EOG_WORKFLOW_NAME,
            move || mako_gpke::EogCommand::SendAntwort {
                accepted,
                versorgungsart,
                bilanzkreis,
                reason,
                haushaltskunde: None,
                enfg_grundlage: None,
                enfg_grund: None,
                stammdaten: mako_engine::payload::Stammdaten::default(),
            },
        )
        .await;
    }

    let refuse = |field: &str, what: &str| {
        DispatchError::InvalidPayload(format!(
            "\"{field}\" is required — {what}, Muss on the Bestätigung EoG 55014 \
             (UTILMD AHB Strom 2.2 Kap. 8.6)"
        ))
    };
    if versorgungsart.is_none() {
        return Err(refuse(
            "versorgungsart",
            "the Versorgungsart ZC9/ZD0/ZE3 (SG10 CCI+Z36, S. 136)",
        ));
    }
    if bilanzkreis.is_none() {
        return Err(refuse(
            "bilanzkreis",
            "the E/G's Bilanzkreis (SG8 SEQ+Z79 Produktpaket, S. 129)",
        ));
    }
    let Some(grundlage) = enfg_grundlage.as_deref() else {
        return Err(refuse(
            "enfg_grundlage",
            "the Grundlage zur Verringerung der Umlagen nach EnFG ZF9/ZG0/ZG1 \
             (SG8 SEQ+Z75 CCI+Z61, S. 138)",
        ));
    };
    use mako_markt::commands::{ENFG_GRUNDLAGEN, ENFG_PRIVILEGIERUNGEN, enfg_mit_grund};
    if !ENFG_GRUNDLAGEN.iter().any(|(c, _)| *c == grundlage) {
        return Err(DispatchError::InvalidPayload(format!(
            "\"enfg_grundlage\" {grundlage:?} is not ZF9, ZG0 or ZG1 (SG10 CCI+Z61 DE 7037, \
             UTILMD AHB Strom 2.2 S. 138)"
        )));
    }
    if let Some(grund) = enfg_grund.as_deref()
        && !ENFG_PRIVILEGIERUNGEN.iter().any(|(c, _)| *c == grund)
    {
        return Err(DispatchError::InvalidPayload(format!(
            "\"enfg_grund\" {grund:?} is not one of ZU5…ZV3 (SG10 CAV DE 7111, UTILMD AHB \
             Strom 2.2 S. 139)"
        )));
    }
    // `CAV` Grund der Privilegierung — Muss „Wenn in derselben SG10 das
    // CCI+Z61++ZF9 … vorhanden" (`[463]`, S. 139), and listed under no other.
    match (enfg_mit_grund(grundlage), enfg_grund.is_some()) {
        (true, false) => {
            return Err(refuse(
                "enfg_grund",
                "the § of the EnFG privilege ZU5…ZV3 beside ZF9 (SG10 CAV, [463], S. 139)",
            ));
        }
        (false, true) => {
            return Err(DispatchError::InvalidPayload(format!(
                "\"enfg_grund\" is stated beside enfg_grundlage {grundlage:?}: the SG10 CAV \
                 Grund der Privilegierung rides only beside ZF9 ([463], UTILMD AHB Strom 2.2 \
                 S. 139)"
            )));
        }
        _ => {}
    }

    let current = super::current_state::<mako_gpke::GpkeEogWorkflow>(
        state,
        malo_id.as_str(),
        mako_gpke::EOG_WORKFLOW_NAME,
    )
    .await?;
    let mako_gpke::EogState::ValidationPassed(data) = current.offen() else {
        return Err(DispatchError::InvalidPayload(format!(
            "the EoG process on {malo_id} owes no answer (state {})",
            current.label()
        )));
    };
    let stichtag = super::eog_stammdaten::stichtag(&data.process_date)?;
    let record = super::eog_stammdaten::lesen(state, malo_id.as_str(), stichtag).await?;
    let marktlokation = super::eog_stammdaten::strom_55014(&record, &data.transaktionsgrund)?;

    dispatch_to_process_in_version::<mako_gpke::GpkeEogWorkflow, _>(
        state,
        malo_id.as_str(),
        mako_gpke::EOG_WORKFLOW_NAME,
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            let cmd = mako_gpke::EogCommand::SendAntwort {
                accepted,
                versorgungsart,
                bilanzkreis,
                reason,
                haushaltskunde: Some(marktlokation.haushaltskunde),
                enfg_grundlage,
                enfg_grund,
                stammdaten: marktlokation.stammdaten,
            };
            let out = mako_gpke::GpkeEogWorkflow::handle(current, cmd.clone())
                .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}

// ── GPKE Zuordnungs-Meldungen (55036 / 55037 / 55038) ─────────────────────────

pub(super) fn cmd_gpke_zuordnung_informieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_zuordnungsmeldung(
        s,
        p,
        mako_gpke::Zuordnungsmeldung::Information,
    ))
}

pub(super) fn cmd_gpke_zuordnung_beenden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_zuordnungsmeldung(
        s,
        p,
        mako_gpke::Zuordnungsmeldung::Beendigung,
    ))
}

pub(super) fn cmd_gpke_msb_zuordnung_beenden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_zuordnungsmeldung(
        s,
        p,
        mako_gpke::Zuordnungsmeldung::MsbBeendigung,
    ))
}

pub(super) fn cmd_gpke_zuordnung_aufheben<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    if p.get("anmeldung_process_id").is_some() {
        return Box::pin(async move {
            use mako_engine::workflow::Workflow as _;
            let (malo, id) = super::displacement_origin(p)?;
            let identity = find_correlated_identity(
                s,
                malo.as_str(),
                mako_gpke::wechselprozesse::WORKFLOW_NAME,
                Some(id),
            )
            .await?;
            if !super::has_signed_confirmation(&s.store, s.tenant_id, id).await? {
                return Err(DispatchError::ConfirmationReceiptPending);
            }
            dispatch_to_identity_in_version::<GpkeSupplierChangeWorkflow, _>(
                s,
                identity,
                |current, fv| {
                    let cmd = SupplierChangeCommand::SendAufhebungen;
                    let output = GpkeSupplierChangeWorkflow::handle(current, cmd.clone())
                        .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
                    super::eog_stammdaten::refuse_what_the_gate_refuses(s, fv, &output.outbox)?;
                    Ok(cmd)
                },
            )
            .await
        });
    }
    Box::pin(dispatch_gpke_zuordnungsmeldung(
        s,
        p,
        mako_gpke::Zuordnungsmeldung::Aufhebung,
    ))
}

/// Dispatch one of the NB's Zuordnungs-Meldungen.
///
/// Called by the `processd` NB module while it decides an Anmeldung: 55036 the
/// moment the Anmeldung arrives on an already-assigned Marktlokation, 55037 and
/// 55038 once the Zuordnung has been confirmed. The condition is the
/// Versorgungsstatus, which lives in `marktd` — this end only renders and
/// records.
///
/// ## Payload fields
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID, or the MaLo-ID of the Tranche |
/// | `empfaenger_mp_id` | string | LFN (55036), LFA (55037), LFZ (55038) |
/// | `transaktionsgrund` | string | `SG4 STS+7` DE 9013 — the Grund the AHB admits for this PID |
/// | `process_date` | string | Muss on 55037/55038, **refused** on 55036 |
/// | `beteiligte_marktpartner` | \[string] | `SG12 NAD+VY` — every Altlieferant (55036) or the auslösende Partei (55038) |
/// | `referenz_vorgangsnummer` | string | `SG6 RFF+TN`, Muss on 55036 |
///
/// A linked notice uses the inquiry’s dispatch window. Its event and outbox entry
/// are committed together after validation. A standalone notice opens its own stream.
async fn dispatch_gpke_zuordnungsmeldung(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    meldung: mako_gpke::Zuordnungsmeldung,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let receiver = require_payload_str(payload, "empfaenger_mp_id")?;
    let transaktionsgrund = require_payload_str(payload, "transaktionsgrund")?;

    if meldung == mako_gpke::Zuordnungsmeldung::Information {
        let id = payload
            .get("anmeldung_process_id")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .ok_or_else(|| {
                DispatchError::InvalidPayload("the 55036 requires its originating Anmeldung".into())
            })?;
        let identity = find_correlated_identity(
            state,
            malo_id.as_str(),
            mako_gpke::wechselprozesse::WORKFLOW_NAME,
            Some(id),
        )
        .await?;
        let process = mako_engine::process::Process::<GpkeSupplierChangeWorkflow, _>::from_identity(
            Arc::clone(&state.store),
            identity,
        );
        let current = process.state().await?;
        let data = current.initiated_data().ok_or_else(|| {
            DispatchError::InvalidPayload("missing originating supplier application".into())
        })?;
        if data.pruefidentifikator.as_u32() == 55_077
            && data.transaktionsgrund_ergaenzung.as_deref() == Some("ZW2")
        {
            return Err(DispatchError::JointTrancheInformationUnresolved);
        }
    }
    if meldung == mako_gpke::Zuordnungsmeldung::Aufhebung && transaktionsgrund == "ZH0" {
        return Err(DispatchError::InvalidPayload(
            "a Lieferbeginn 55038 (ZH0) requires its originating anmeldung_process_id".into(),
        ));
    }
    if meldung == mako_gpke::Zuordnungsmeldung::Beendigung {
        if transaktionsgrund == "ZG6" {
            return Err(DispatchError::InvalidPayload(
                "the EEG Tranche notice is issued from its NB generation assignment".into(),
            ));
        }
        let linked = payload.get("anmeldung_process_id").is_some();
        if linked != (transaktionsgrund == "ZC8") {
            return Err(DispatchError::InvalidPayload(
                "a Lieferbeginn 55037 (ZC8) requires its originating anmeldung_process_id".into(),
            ));
        }
    }

    let domain_cmd = mako_gpke::ZuordnungsmeldungCommand::Senden {
        meldung,
        sender: MarktpartnerCode::new(state.own_mp_id(&["NB"], "")?),
        receiver: MarktpartnerCode::new(receiver),
        location_id: malo_id.clone(),
        // `SG5 LOC` DE 3227. `Z16` Marktlokation unless the caller names another
        // object: `Z21` for a Tranche, `Z17` for the Messlokation a 55611 may
        // address. `tranche: true` stays accepted as the common shorthand.
        lokationstyp: payload
            .get("lokationstyp")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .or_else(|| {
                payload
                    .get("tranche")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                    .then(|| mako_gpke::zuordnungsmeldung::LOC_TRANCHE.to_owned())
            }),
        transaktionsgrund,
        process_date: payload
            .get("process_date")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        beteiligte: beteiligte_marktpartner(payload),
        referenz_vorgangsnummer: payload
            .get("referenz_vorgangsnummer")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    };

    if payload.get("anmeldung_process_id").is_some() {
        let anmeldung = require_payload_str(payload, "anmeldung_process_id")?;
        let key = anmeldung_meldepflicht_key(&anmeldung)?;
        let confirmed = if meldung == mako_gpke::Zuordnungsmeldung::Beendigung {
            let id =
                serde_json::from_value(payload["anmeldung_process_id"].clone()).map_err(|_| {
                    DispatchError::InvalidPayload("invalid anmeldung_process_id".into())
                })?;
            let parent =
                find_correlated_identity(state, malo_id.as_str(), "gpke-supplier-change", Some(id))
                    .await?;
            let process =
                mako_engine::process::Process::<GpkeSupplierChangeWorkflow, _>::from_identity(
                    Arc::clone(&state.store),
                    parent,
                );
            let parent = process.state().await?;
            let data = match parent {
                mako_gpke::SupplierChangeState::AntwortGesendet { data, .. }
                | mako_gpke::SupplierChangeState::Active(data)
                    if matches!(data.pruefidentifikator.as_u32(), 55_001 | 55_077) =>
                {
                    data
                }
                _ => {
                    return Err(DispatchError::InvalidPayload(
                        "the originating Anmeldung must be confirmed before sending 55037".into(),
                    ));
                }
            };
            let date = require_payload_str(payload, "process_date")?;
            if super::eog_stammdaten::stichtag(&date)?
                != super::eog_stammdaten::stichtag(
                    data.lfa_lieferende.as_deref().unwrap_or(&data.process_date),
                )?
            {
                return Err(DispatchError::InvalidPayload(
                    "the end date differs from the confirmed Anmeldung".into(),
                ));
            }
            if !super::has_signed_confirmation(&state.store, state.tenant_id, id).await? {
                return Err(DispatchError::ConfirmationReceiptPending);
            }
            Some(data)
        } else {
            None
        };
        return dispatch_to_process_in_version::<GpkeBeendigungZuordnungWorkflow, _>(
            state,
            &key,
            mako_gpke::BEENDIGUNG_ZUORDNUNG_WORKFLOW_NAME,
            move |current, fv| {
                use mako_engine::workflow::Workflow as _;
                if let Some(parent) = &confirmed {
                    let mako_gpke::BeendigungZuordnungState::LfaAntwort {
                        data,
                        meldepflichten,
                        ..
                    } = current.offen()
                    else {
                        return Err(DispatchError::InvalidPayload(
                            "the incumbent has not released the assignment".into(),
                        ));
                    };
                    if super::eog_stammdaten::stichtag(&data.process_date)?
                        != super::eog_stammdaten::stichtag(&parent.process_date)?
                        || data.location_id != parent.location_id
                        || data.sender != parent.grid_operator
                        || meldepflichten.lfn_mp_id.as_deref() != Some(parent.new_supplier.as_str())
                        || meldepflichten.anmeldung_vorgangsnummer != parent.vorgangsnummer
                    {
                        return Err(DispatchError::InvalidPayload(
                            "the confirmed Anmeldung differs from the originating inquiry".into(),
                        ));
                    }
                }
                let cmd = mako_gpke::BeendigungZuordnungCommand::SendeMeldung(Box::new(domain_cmd));
                let out = GpkeBeendigungZuordnungWorkflow::handle(current, cmd.clone())
                    .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
                super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
                Ok(cmd)
            },
        )
        .await;
    }
    spawn_meldung_process::<mako_gpke::GpkeZuordnungsmeldungWorkflow>(
        state,
        mako_gpke::ZUORDNUNGSMELDUNG_WORKFLOW_NAME,
        &malo_id,
        domain_cmd,
    )
    .await
}

// ── GPKE Anfrage zur Beendigung der Zuordnung (55010, NB → LFA) ───────────────

pub(super) fn cmd_gpke_beendigung_zuordnung_anfragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_beendigung_zuordnung_anfragen(s, p))
}

/// Dispatch the NB's Anfrage zur Beendigung der Zuordnung (UTILMD 55010).
///
/// Issued by the `processd` NB module when `mako_pruefung` answers
/// [`NbEntscheidung::AnfrageErforderlich`](mako_pruefung::NbEntscheidung::AnfrageErforderlich)
/// — GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 1 Prüfschritt 4.
///
/// ## Payload fields
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID, or the MaLo-ID of the Tranche |
/// | `lfa_mp_id` | string | The incumbent Lieferant being asked to release it |
/// | `process_date` | string | The Zuordnungsende requested — the LFN's Zuordnungsbeginn |
/// | `anmeldung_process_id` | string | The Anmeldung to resume once the answer lands |
/// | `transaktionsgrund` | string | Original move or switch reason, E01 or E03 |
/// | `transaktionsgrund_ergaenzung` | string | Inquiry object, ZW3/ZW4/ZW5/ZAP |
/// | `anmeldung_vorgangsnummer` | string | Original LFN reference required to send its linked Information |
/// | `anmeldung_eingang` | string | RFC 3339 — the instant the Anmeldung arrived (its ÜT), which the LFA's 09:00 window and the Meldepflichten count from |
/// | `kunde_name`, `kunde_namensformat` | string | Original name and Z01/Z02 format on ZW4/ZAP ([279], [572]) |
/// | `lfn_mp_id` | string | `SG12 NAD+VY`, the Neulieferant (`[567]`) |
///
/// The **09:00 Uhr des 1. WT** window is registered on the spawned process.
/// Its expiry is a Zustimmung, not a failure, so it carries its own deadline
/// label — see `mako_gpke::NB_ANFRAGE_WINDOW_LABEL`.
async fn dispatch_gpke_beendigung_zuordnung_anfragen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let lfa_mp_id = require_payload_str(payload, "lfa_mp_id")?;
    let process_date = require_payload_str(payload, "process_date")?;
    let anmeldung_process_id = require_payload_str(payload, "anmeldung_process_id")?;
    let eingang = time::OffsetDateTime::parse(
        &require_payload_str(payload, "anmeldung_eingang")?,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|e| {
        DispatchError::InvalidPayload(format!(
            "\"anmeldung_eingang\" is not an RFC 3339 instant: {e}"
        ))
    })?;
    let original = require_payload_str(payload, "anmeldung_vorgangsnummer")?;
    let lfn = require_payload_str(payload, "lfn_mp_id")?;
    let zuordnungsbeginn = super::eog_stammdaten::stichtag(&process_date)?;
    let trigger = super::inquiry_origin(
        state,
        super::InquiryOrigin {
            process_id: &anmeldung_process_id,
            location: malo_id.as_str(),
            new_supplier: &lfn,
            transaction: &original,
            requested_start: zuordnungsbeginn,
            received_at: eingang,
        },
        false,
    )
    .await?;

    let notice_key = anmeldung_meldepflicht_key(&anmeldung_process_id)?;
    let nb = state.own_mp_id(&["NB"], "")?;
    let vorgangsnummer = super::vorgangsnummer::neu("ANF");
    let reply_key = mako_gpke::beendigung_zuordnung::antwort_key(&nb, &lfa_mp_id, &vorgangsnummer);
    let due_at = mako_fristen::antwort::antwort_deadline(
        mako_gpke::beendigung_zuordnung::ANFRAGE_PID,
        eingang,
    )
    .ok_or_else(|| DispatchError::InvalidPayload("no deadline for the 55010 inquiry".into()))?;
    let domain_cmd = mako_gpke::BeendigungZuordnungCommand::Anfragen {
        due_at,
        sender: MarktpartnerCode::new(nb),
        receiver: MarktpartnerCode::new(lfa_mp_id),
        location_id: malo_id.clone(),
        uet_lieferanmeldung: mako_fristen::berlin_date(eingang),
        transaktionsgrund: require_payload_str(payload, "transaktionsgrund")?,
        ergaenzung: require_payload_str(payload, "transaktionsgrund_ergaenzung")?,
        process_date,
        vorgangsnummer,
        anmeldung_process_id,
        anmeldung_vorgangsnummer: original,
        kunde_name: payload
            .get("kunde_name")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        kunde_namensformat: payload
            .get("kunde_namensformat")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        lfn_mp_id: Some(lfn),
    };

    let workflow_id = WorkflowId::new(
        mako_gpke::BEENDIGUNG_ZUORDNUNG_WORKFLOW_NAME,
        latest_format_version(),
    );
    // 09:00 Uhr des 1. WT nach dem ÜT der Anmeldung — `mako_fristen::antwort`
    // resolves it from the trigger PID, the same table `makod` sizes every
    // other process window from.
    let mut deadlines = vec![(mako_gpke::NB_ANFRAGE_WINDOW_LABEL, due_at)];
    let [information, end] = match trigger {
        55_001 => [
            mako_fristen::meldung::meldepflicht(55_001, 55_036),
            mako_fristen::meldung::meldepflicht(55_001, 55_037),
        ],
        55_077 => [
            mako_fristen::meldung::meldepflicht(55_077, 55_036),
            mako_fristen::meldung::meldepflicht(55_077, 55_037),
        ],
        _ => {
            return Err(DispatchError::InvalidPayload(
                "unexpected application PID".into(),
            ));
        }
    };
    for (row, label) in [
        (
            information,
            mako_gpke::beendigung_zuordnung::MELDEPFLICHT_INFORMATION_LABEL,
        ),
        (
            end,
            mako_gpke::beendigung_zuordnung::MELDEPFLICHT_BEENDIGUNG_LABEL,
        ),
    ] {
        let row = row.ok_or_else(|| {
            DispatchError::InvalidPayload(format!("missing deadline for {label}"))
        })?;
        deadlines.push((
            label,
            row.due_at(
                eingang,
                zuordnungsbeginn,
                mako_fristen::HolidayCalendar::BdewMaKo,
            ),
        ));
    }
    let process_id = spawn_process::<GpkeBeendigungZuordnungWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &deadlines,
        &[malo_id.as_str(), &notice_key, &reply_key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

// ── GPKE Lieferende von NB an LF (55007, NB → LF) ─────────────────────────────

pub(super) fn cmd_gpke_nb_lieferende_ankuendigen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_gpke_nb_lieferende_ankuendigen(s, p))
}

/// Dispatch the NB's Ankündigung der Beendigung der Zuordnung (UTILMD 55007).
///
/// Delivery of the original E02 to the LF starts the 05:00–06:00 Berlin
/// silence window on the next WT. Replies correlate by both parties and the
/// original SG4 IDE+24. GPKE Teil 2 Kap. 2.5.2.2 Nr. 1–3, S. 60–62.
///
/// Both the Ankündigung and the possible timed Beendigung must pass the
/// process edition's AHB before the announcement can be queued.
///
/// ## Payload — [`mako_markt::commands::GpkeNbLieferendeAnkuendigen`]
///
/// | Field | Type | Notes |
/// |---|---|---|
/// | `malo_id` | string | Marktlokations-ID, or the MaLo-ID of the Tranche |
/// | `lf_mp_id` | string | The Lieferant whose Zuordnung ends |
/// | `zuordnungsende` | string | `SG4 DTM+93`, `YYYY-MM-DD` or `YYYYMMDD` |
/// | `transaktionsgrund` | string | `ZQ7` / `ZT0` |
/// | `transaktionsgrund_ergaenzung` | string | `ZW3` / `ZW4` / `ZW5` / `ZAP` |
///
/// Any other key is refused.
async fn dispatch_gpke_nb_lieferende_ankuendigen(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::nb_lieferende;

    let body: mako_markt::commands::GpkeNbLieferendeAnkuendigen =
        mako_service::json_from_value(payload.clone()).map_err(|e| {
            DispatchError::InvalidPayload(format!("gpke.nb-lieferende.ankuendigen payload: {e}"))
        })?;
    let malo_id = extract_malo_id(&serde_json::json!({ "malo_id": body.malo_id }))?;
    let tag = |d: &str| -> Result<String, DispatchError> {
        super::eog_stammdaten::stichtag(d)?
            .format(time::macros::format_description!("[year][month][day]"))
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))
    };
    let zuordnungsende = tag(&body.zuordnungsende)?;
    // The Stilllegung's facts. The workflow refuses them under any other Grund
    // and refuses a `Z33` without them.
    let stilllegung = match (body.geraeteausbaudatum, body.msb_mp_id) {
        (None, None) if body.msbz.is_none() && body.lfz.is_none() => None,
        (Some(datum), Some(msb)) => {
            let zukuenftig = |z: mako_markt::commands::ZukuenftigeZuordnung| {
                Ok::<_, DispatchError>(nb_lieferende::ZukuenftigeZuordnung {
                    mp_id: MarktpartnerCode::new(z.mp_id),
                    zuordnungsbeginn: tag(&z.zuordnungsbeginn)?,
                })
            };
            Some(nb_lieferende::Stilllegung {
                geraeteausbaudatum: tag(&datum)?,
                msb: MarktpartnerCode::new(msb),
                msbz: body.msbz.map(zukuenftig).transpose()?,
                lfz: body.lfz.map(zukuenftig).transpose()?,
            })
        }
        _ => {
            return Err(DispatchError::InvalidPayload(
                "gpke.nb-lieferende.ankuendigen: a Stilllegung (Z33) names both \
                 \"geraeteausbaudatum\" (SG4 DTM+206, Bedingung [79]) and \"msb_mp_id\" \
                 (GPKE Teil 2 Kap. 2.5.2.2 Nr. 11)"
                    .to_owned(),
            ));
        }
    };

    let vorgangsnummer = super::vorgangsnummer::neu("");
    let nb = state.own_mp_id(&["NB"], "")?;
    let vorgang_key = nb_lieferende::nb_vorgang_key(&nb, &body.lf_mp_id, &vorgangsnummer);
    let domain_cmd = mako_gpke::NbLieferendeCommand::Ankuendigen(Box::new(
        mako_gpke::NbLieferendeAnkuendigung {
            sender: MarktpartnerCode::new(nb),
            receiver: MarktpartnerCode::new(body.lf_mp_id),
            location_id: malo_id.clone(),
            zuordnungsende,
            transaktionsgrund: body.transaktionsgrund,
            transaktionsgrund_ergaenzung: body.transaktionsgrund_ergaenzung,
            vorgangsnummer,
            beendigung_vorgangsnummer: super::vorgangsnummer::neu(""),
            stilllegung,
        },
    ));
    {
        let new = mako_gpke::NbLieferendeState::New;
        let out = mako_gpke::GpkeNbLieferendeWorkflow::handle(&new, domain_cmd.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        let angekuendigt = out
            .events
            .iter()
            .fold(new, mako_gpke::GpkeNbLieferendeWorkflow::apply);
        let mako_gpke::NbLieferendeState::Angekuendigt(data) = angekuendigt else {
            return Err(DispatchError::InvalidPayload(
                "missing announced termination".into(),
            ));
        };
        let mut outbox = out.outbox;
        outbox.extend(data.silence_preview());
        super::eog_stammdaten::refuse_what_the_gate_refuses(
            state,
            &latest_format_version(),
            &outbox,
        )?;
    }

    // Only a running Ankündigung on the Marktlokation blocks: a second one
    // would end the same Zuordnung twice.
    let occupancy = find_occupying_process::<mako_gpke::GpkeNbLieferendeWorkflow>(
        state,
        malo_id.as_str(),
        mako_gpke::NB_LIEFERENDE_WORKFLOW_NAME,
    )
    .await?;
    if let Some(dup_id) = occupancy.process {
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    let workflow_id = WorkflowId::new(
        mako_gpke::NB_LIEFERENDE_WORKFLOW_NAME,
        latest_format_version(),
    );
    let process_id = spawn_process::<mako_gpke::GpkeNbLieferendeWorkflow>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[],
        &[malo_id.as_str(), &vorgang_key],
    )
    .await?;
    Ok(DispatchOutcome::Spawned { process_id })
}

/// A marktd writer is an origin only if its own confirmed application establishes this assignment.
#[must_use = "retain the verified assignment origin"]
pub(super) async fn confirmed_assignment_origin(
    state: &CommandsApiState,
    writer: ProcessId,
    parent: &str,
    nb: &str,
    assignment: &mako_markt::repository::LfZuordnung,
) -> Result<Option<ProcessId>, DispatchError> {
    use mako_engine::{event_store::EventStore as _, ids::StreamId};
    use mako_gpke::wechselprozesse::{SupplierChangeEvent, WORKFLOW_NAME};
    let history = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &writer))
        .await?;
    let Some(opening) = history
        .first()
        .filter(|e| e.workflow_id.name.as_ref() == WORKFLOW_NAME)
    else {
        return Ok(None);
    };
    let decode = |e: &mako_engine::envelope::EventEnvelope| {
        <mako_gpke::wechselprozesse::GpkeSupplierChangeWorkflow as mako_engine::workflow::Workflow>::decode_event(&e.event_type, e.schema_version, e.payload.clone())
    };
    let SupplierChangeEvent::Initiated {
        pruefidentifikator,
        new_supplier,
        grid_operator,
        location_id,
        process_date,
        ..
    } = decode(opening)?
    else {
        return Ok(None);
    };
    let expected = match pruefidentifikator.as_u32() {
        55_001 => 55_002,
        55_077 => 55_078,
        _ => return Ok(None),
    };
    if new_supplier.as_str() != assignment.lf_mp_id
        || grid_operator.as_str() != nb
        || super::eog_stammdaten::stichtag(&process_date)
            .ok()
            .is_none_or(|date| Some(date) != assignment.zuordnungsbeginn)
    {
        return Ok(None);
    }
    let Some(answer) = history
        .iter()
        .find(|e| e.event_type.as_ref() == "SupplierChangeAntwortGesendet")
    else {
        return Ok(None);
    };
    let SupplierChangeEvent::AntwortGesendet {
        accepted: true,
        response_pid: Some(pid),
        tranche,
        ..
    } = decode(answer)?
    else {
        return Ok(None);
    };
    let same_assignment = match (tranche.as_deref(), assignment.tranche_id.as_deref()) {
        (None, None) => location_id.as_str() == parent,
        (Some(t), Some(id)) => {
            t.parent.as_str() == parent
                && t.tranche.tranche_id.as_str() == id
                && t.tranche
                    .prozent
                    .as_deref()
                    .and_then(|value| value.parse::<rust_decimal::Decimal>().ok())
                    == Some(assignment.prozent)
        }
        _ => false,
    };
    Ok((same_assignment && pid.as_u32() == expected).then_some(writer))
}
