//! GaBi Gas adapter registries (INVOIC, Nomination, Allocation).
//!
//! Split out of the flat `adapters` module; shared helpers live in `super`.

use super::*;
// ── GaBi Gas INVOIC billing (PIDs 31010, 31007, 31008) ──────────────────────────────────────────────────────────

/// Build an [`AdapterRegistry`] for [`GaBiGasInvoicWorkflow`].
///
/// Extracts INVOIC fields to construct a [`InvoicCommand::ReceiveInvoic`]
/// for GaBi Gas billing PIDs:
/// - **31010** (Kapazitätsrechnung, NB → KN — INVOIC AHB 1.0b Kap. 3.1.4)
/// - **31007** (Aggreg. MMM-Rechnung Gas, NB → MGV)
/// - **31008** (Aggreg. MMM-Rechnung Gas selbst ausgestellt, NB → MGV)
///
/// Note: PID 31011 (Rechnung sonstige Leistung / AWH Sperrprozesse Gas, NB → LF)
/// belongs to GeLi Gas (BK7-24-01-009) and is handled by
/// `geli_gas_sperrprozesse_invoic_registry()` in `mako-geli-gas`.
///
/// Regulatory basis: BK7-24-01-008 (GaBi Gas 2.1).
#[must_use]
pub fn gabi_gas_invoic_registry() -> AdapterRegistry<GaBiGasInvoicWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GaBi Gas INVOIC adapter".into(),
                )
            })?;

            let AnyMessage::Invoic(inv) = msg else {
                return Err(EngineError::Deserialization(
                    "GaBi Gas INVOIC adapter: expected INVOIC message".into(),
                ));
            };

            let pid = edi_energy::EdiEnergyMessage::detect_pruefidentifikator(inv)
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GaBi Gas INVOIC adapter: no Prüfidentifikator in the INVOIC ({e})"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let (issuer, payer, invoice_ref) = invoice_address(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "INVOIC requires its issuer, payer and BGM document number".into(),
                )
            })?;

            Ok(InvoicCommand::ReceiveInvoic {
                second_answer_due: None,
                pid,
                sender: MarktpartnerCode::new(issuer),
                recipient: MarktpartnerCode::new(payer),
                invoice_ref: MessageRef::new(invoice_ref),
                document_date: inv
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                validation_passed,
                validation_errors,
                // The BO4E `Rechnung` rides along so `invoicd` can run its
                // plausibility checks straight off the ProcessInitiated
                // payload, as it already does for GPKE and WiM.
                rechnung: Some(Box::new(build_rechnung(inv.segments(), inv.decimal_mark()))),
                // `SG1 RFF+ACE` and `IMD+7081` — Muss on the wire, and BO4E
                // has no field for either. The first is what `E_0264`
                // Prüfschritt 40 compares against the order on record; the
                // second states which Use-Case a shared PID belongs to.
                bestellung_ref: rff_ace(inv.segments()),
                rechnungstyp: imd_rechnungstyp(inv.segments()),
            })
        },
    ));
    registry
}

// ── GaBi Gas Nomination — NOMINT / NOMRES (DVGW PIDs 70030–70039) ────────────

/// Build an [`AdapterRegistry`] for [`GaBiGasNominationWorkflow`].
///
/// Handles outbound NOMINT (PIDs 70030–70034, Transportkunde → NB/MGV) and the
/// inbound NOMRES that answers it (PIDs 70035–70039).
///
/// The routing key is the Prüfidentifikator DVGW puts in `SG1 RFF+Z13`; it is
/// read off the wire, not synthesised from the message type and a role code.
///
/// Regulatory basis: `KoV` (Kooperationsvereinbarung Gas), BNetzA BK7-24-01-008.
#[must_use]
pub fn gabi_gas_nomination_registry() -> AdapterRegistry<GaBiGasNominationWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<DvgwMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected DvgwMessage for GaBi Gas Nomination adapter".into(),
                )
            })?;

            let pid = msg.pruefidentifikator.ok_or_else(|| {
                EngineError::Deserialization(
                    "GaBi Gas Nomination adapter: no Prüfidentifikator in SG1 RFF+Z13".into(),
                )
            })?;
            let gas_day = dvgw_gas_day(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "GaBi Gas Nomination adapter: no usable DTM+Z01 Gültigkeitszeitraum — \
                     the gas day cannot be determined"
                        .into(),
                )
            })?;

            if DvgwDocument::for_pid(pid.as_u32()) != Some(msg.document) {
                return Err(EngineError::Deserialization(
                    "the nomination document type does not match RFF+Z13".into(),
                ));
            }
            let party = |role: &str| {
                let mut matching = msg.parties.iter().filter(|p| p.role == role);
                matching
                    .next()
                    .map(|p| &p.id)
                    .filter(|id| !id.is_empty() && matching.next().is_none())
                    .cloned()
                    .ok_or_else(|| {
                        EngineError::Deserialization(format!(
                            "nomination requires a single NAD+{role}"
                        ))
                    })
            };
            let sender_eic = party("MS")?;
            let receiver_eic = party("MR")?;
            let message_ref = MessageRef::new(msg.message_ref.as_str());

            match msg.message_type {
                DvgwMessageType::Nomint => {
                    // The Dokumentennummer is the nomination's own identity. The
                    // NOMRES answering it carries no reference back, so the pair
                    // is matched on the business key, not on this.
                    let nomination_ref = msg
                        .document_number
                        .as_deref()
                        .filter(|v| !v.trim().is_empty())
                        .map(MessageRef::new)
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "NOMINT requires its own document number".into(),
                            )
                        })?;
                    let forwarded = if pid.as_u32() == 70_034 {
                        let (document, processed_at) =
                            msg.forwarded_original().ok_or_else(|| {
                                EngineError::Deserialization(
                                    "70034 requires the original NOMINT BGM and its DTM+9".into(),
                                )
                            })?;
                        Some(mako_gabi_gas::ForwardedOriginal {
                            nomination_ref: MessageRef::new(document),
                            processed_at,
                        })
                    } else if msg.original_nomination_ref().is_some()
                        || msg.original_nomination_datetime.is_some()
                    {
                        return Err(EngineError::Deserialization(
                            "only 70034 permits SG1 RFF+AGO/DTM+9".into(),
                        ));
                    } else {
                        None
                    };
                    // This tenant is the NB/MGV the NOMINT is addressed to: it
                    // records the nomination and owes the NOMRES.
                    Ok(NominationCommand::ReceiveNomint {
                        forwarded,
                        pruefidentifikator: pid.as_u32(),
                        sender_eic,
                        receiver_eic,
                        gas_day,
                        nomination_ref,
                        // The answer restates these, so they are read off the
                        // wire rather than reconstructed from a total.
                        positions: nomination_positions(&msg.items),
                        // Every position of a NOMINT is the nomination itself, so
                        // all of them count.
                        nominated_kwh: msg.single_energy_kwh(|_| true),
                    })
                }
                DvgwMessageType::Nomres => {
                    // NOMRES has no status segment, so only the document-name code
                    // says what this message decides — and only a *Bestätigung*
                    // decides anything. A Matching-Benachrichtigung (07G/19G)
                    // reports the state of the match and is filtered out upstream,
                    // in the ingest arm, so it can never reach here and be turned
                    // into a terminal outcome.
                    let acceptance = match msg.document {
                        DvgwDocument::Bestaetigung
                        | DvgwDocument::VhpBestaetigung
                        | DvgwDocument::BestaetigungFlexibilitaetsuebertragung => {
                            NomresAcceptance::Accepted
                        }
                        other => NomresAcceptance::Other(other.code().to_owned()),
                    };

                    // Only the recipient's own side counts, and only **one** label
                    // of it. NOMRES 4.7 §3.2 labels a position `16G` Bestätigt,
                    // `12G`/`13G` Akzeptiert vom (benachbarten) Netzbetreiber,
                    // `14G`/`15G` Verarbeitet, `17G` Nominiert vom Empfänger and
                    // `18G` Nominiert vom Geschäftspartner; a message may carry
                    // several for the same position. Selecting two sums two
                    // figures for one quantity, which is the same double-count as
                    // including `18G` — a curtailment then reads as an
                    // over-confirmation.
                    //
                    // The first label present wins, closest to what will flow
                    // first: the matched result, then what the (neighbouring)
                    // Netzbetreiber accepted or processed, then the nomination
                    // itself as the NOMRES restates it.
                    use dvgw_edi::model::imd;
                    const OWN_SIDE: [&str; 6] = [
                        imd::GEMATCHT,
                        imd::AKZEPTIERT_NB,
                        imd::AKZEPTIERT_NACHBAR_NB,
                        imd::VERARBEITET_NB,
                        imd::VERARBEITET_NACHBAR_NB,
                        imd::NOMINIERT,
                    ];
                    let label = |code: &'static str| {
                        move |item: &dvgw_edi::LineItem| item.description_code() == Some(code)
                    };
                    let chosen = OWN_SIDE
                        .into_iter()
                        .find(|code| msg.items.iter().any(label(code)));
                    let confirmed_kwh = match chosen {
                        Some(code) => msg.single_energy_kwh(label(code)),
                        // Unlabelled: the message states one side only, so every
                        // position is that side.
                        None => msg.single_energy_kwh(|item: &dvgw_edi::LineItem| {
                            item.description_code().is_none()
                        }),
                    };

                    let positions = nomination_positions(
                        msg.items
                            .iter()
                            .filter(|item| item.description_code() == chosen),
                    );
                    Ok(NominationCommand::ReceiveNomres {
                        pruefidentifikator: pid.as_u32(),
                        sender: sender_eic,
                        receiver: receiver_eic,
                        positions,
                        nomres_ref: message_ref,
                        acceptance,
                        gas_day,
                        confirmed_kwh,
                        rejection_reason: None,
                    })
                }
                other @ (DvgwMessageType::Alocat | DvgwMessageType::Ssqnot) => {
                    Err(EngineError::Deserialization(format!(
                        "GaBi Gas Nomination adapter: expected NOMINT or NOMRES, got {other}"
                    )))
                }
            }
        },
    ));
    registry
}

// ── GaBi Gas Allocation — ALOCAT (DVGW PIDs 70001–70023) ─────────────────────

/// Build an [`AdapterRegistry`] for [`GaBiGasAllocationWorkflow`].
///
/// Handles inbound ALOCAT allocation messages. No response is sent — this is a
/// receive-and-record workflow.
///
/// Regulatory basis: `KoV` (Kooperationsvereinbarung Gas), BNetzA BK7-24-01-008.
#[must_use]
pub fn gabi_gas_allocation_registry() -> AdapterRegistry<GaBiGasAllocationWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<DvgwMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected DvgwMessage for GaBi Gas Allocation adapter".into(),
                )
            })?;
            if msg.message_type != DvgwMessageType::Alocat {
                return Err(EngineError::Deserialization(format!(
                    "GaBi Gas Allocation adapter: expected ALOCAT, got {}",
                    msg.message_type
                )));
            }

            let pid = msg.pruefidentifikator.ok_or_else(|| {
                EngineError::Deserialization(
                    "GaBi Gas Allocation adapter: no Prüfidentifikator in SG1 RFF+Z13".into(),
                )
            })?;
            let gas_day = dvgw_gas_day(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "GaBi Gas Allocation adapter: no usable DTM+Z01 Gültigkeitszeitraum — \
                     the gas day cannot be determined"
                        .into(),
                )
            })?;

            // The version is stated by the document-name code, not assumed:
            // reporting every message as `Initial` hides whether the binding
            // final allocation ever arrived, which is what the § 47 Ziffer 1 KoV XV deadline
            // watches for.
            //
            // `X5G` (Endgültige Allokation) is `Endgueltig`, not `Final`. DVGW
            // publishes `X6G`/`X7G` Korrigierte Allokation as messages that
            // follow the endgültige one, while the workflow treats `Final` as
            // settled and refuses any later correction — so `Final` would drop
            // every correction that arrives afterwards. `Endgueltig` records
            // that the obligation the final-allocation window watches is
            // discharged and still admits the corrections.
            let version = match msg.document {
                DvgwDocument::EndgueltigeAllokation => AllocationVersion::Endgueltig,
                DvgwDocument::KorrigierteAllokationBilanzierungsbrennwert
                | DvgwDocument::KorrigierteAllokationAbrechnungsbrennwert
                | DvgwDocument::KorrigierteMengenmeldungNkp => AllocationVersion::Correction(1),
                _ => AllocationVersion::Initial,
            };

            Ok(AllocationCommand::ReceiveAlocat {
                pruefidentifikator: pid.as_u32(),
                sender_eic: msg.sender().map(|p| p.id.clone()).unwrap_or_default(),
                receiver_eic: msg.receiver().map(|p| p.id.clone()).unwrap_or_default(),
                gas_day,
                version,
                // A DVGW `QTY` is a **rate** in kWh/h over the period its own
                // `DTM+2` names, so the allocated energy is Σ(rate × duration) —
                // never the sum of the values, which adds rates together.
                // `single_energy_kwh` refuses when the message mixes Einspeisung
                // (`Z02`) and Ausspeisung (`Z03`), because one scalar across them
                // is a net position, and when any quantity could not be
                // integrated, because a partial total understates the gas day.
                allocated_quantity: msg
                    .single_energy_kwh(|_| true)
                    .map(mako_gabi_gas::GasQuantity::from_kwh),
                clearing_number: msg.clearingnummer().map(str::to_owned),
                message_ref: MessageRef::new(msg.message_ref.as_str()),
            })
        },
    ));
    registry
}

// ── GaBi Gas Mehr-/Mindermengen — SSQNOT (DVGW PIDs 70095/70096) ─────────────

/// Build an [`AdapterRegistry`] for [`GaBiGasMehrMindermengenWorkflow`].
///
/// Handles the inbound SSQNOT the Netzbetreiber sends the MGV. No response is
/// sent — a receive-and-record workflow, one process per Netzkonto and
/// Abrechnungszeitraum (SSQNOT 5.7 §3.3, `ZO-T1:SSQNOT` plus the `DTM+Z01`
/// period).
///
/// Regulatory basis: BNetzA BK7-24-01-008 (GaBi Gas 2.1), DVGW SSQNOT 5.7.
#[must_use]
pub fn gabi_gas_mehr_mindermengen_registry() -> AdapterRegistry<GaBiGasMehrMindermengenWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<DvgwMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected DvgwMessage for GaBi Gas Mehr-/Mindermengen adapter".into(),
                )
            })?;
            let pid = msg.pruefidentifikator.ok_or_else(|| {
                EngineError::Deserialization(
                    "GaBi Gas Mehr-/Mindermengen adapter: no Prüfidentifikator in SG1 RFF+Z13"
                        .into(),
                )
            })?;
            // The record reader refuses what the Segmentlayout refuses: no
            // Netzkonto, no Verfahren, a non-numeric Menge, a foreign
            // qualifier. Booking any of those against a Netzkonto would be a
            // settlement error nothing downstream can detect.
            let record =
                dvgw_edi::ssqnot::MehrMindermengenmeldung::from_message(msg).map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GaBi Gas Mehr-/Mindermengen adapter: {e}"
                    ))
                })?;
            Ok(MehrMindermengenCommand::ReceiveSsqnot(
                mako_gabi_gas::MehrMindermengenData {
                    pruefidentifikator: pid.as_u32(),
                    netzbetreiber: record.netzbetreiber,
                    marktgebietsverantwortlicher: msg
                        .receiver()
                        .map(|p| p.id.clone())
                        .unwrap_or_default(),
                    netzkonto: record.netzkonto,
                    zeitraum_von: record.zeitraum.start.date(),
                    zeitraum_bis: record.zeitraum.end.date(),
                    verfahren: record.verfahren.into(),
                    mehrmenge_kwh: record.mehrmenge_kwh,
                    mindermenge_kwh: record.mindermenge_kwh,
                    message_ref: MessageRef::new(msg.message_ref.as_str()),
                },
            ))
        },
    ));
    registry
}

/// The `LIN` positions of a DVGW message as the nomination workflow holds them.
///
/// A `LOC` group is one period of one point (the DVGW column admits one
/// `DTM+2` and one `QTY` per group), so the groups of a point are folded back
/// into one position with its rates in wire order.
fn nomination_positions<'a>(
    items: impl IntoIterator<Item = &'a dvgw_edi::LineItem>,
) -> Vec<mako_gabi_gas::NominationPosition> {
    use dvgw_edi::model::nad;
    let mut out: Vec<mako_gabi_gas::NominationPosition> = Vec::new();
    for item in items {
        let party = |role: &str| item.party(role).map(|p| p.id.clone());
        for location in &item.locations {
            for quantity in &location.quantities {
                let (Some(value), Some(period)) = (quantity.value, quantity.period) else {
                    continue;
                };
                let menge = mako_gabi_gas::NominationMenge {
                    von: period.start,
                    bis: period.end,
                    kwh_pro_h: value,
                };
                let ort = location.code.clone().unwrap_or_default();
                match out.iter_mut().find(|p| {
                    p.ort == ort
                        && p.ort_qualifier == location.qualifier
                        && p.richtung == quantity.qualifier
                        && p.bilanzkreis_intern
                            == party(nad::BILANZKREIS_INTERN).unwrap_or_default()
                        && p.bilanzkreis_extern == party(nad::BILANZKREIS_EXTERN)
                }) {
                    Some(position) => position.mengen.push(menge),
                    None => out.push(mako_gabi_gas::NominationPosition {
                        ort_qualifier: location.qualifier.clone(),
                        ort,
                        richtung: quantity.qualifier.clone(),
                        bilanzkreis_intern: party(nad::BILANZKREIS_INTERN).unwrap_or_default(),
                        bilanzkreis_extern: party(nad::BILANZKREIS_EXTERN),
                        mengen: vec![menge],
                    }),
                }
            }
        }
    }
    out
}

// ── GaBi Gas MMMA — the GNB's Abonnement (ORDERS 17110) ──────────────────────

/// Build an [`AdapterRegistry`] for [`mako_gabi_gas::GaBiGasMmmaWorkflow`]:
/// the LF's Anforderung Allokationsliste (ORDERS 17110, ORDERS AHB 1.1b Kap.
/// 4.2, S. 23–24) becomes `ReceiveAnforderung` — `IMD` DE 7081 `Z01` / `Z02`
/// and the `DTM+273` Betrachtungszeitintervall in `610` `CCYYMM`.
#[must_use]
pub fn gabi_gas_mmma_registry() -> AdapterRegistry<mako_gabi_gas::GaBiGasMmmaWorkflow> {
    use mako_gabi_gas::mmma::{Anforderung, MmmaCommand};
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GaBi Gas MMMA adapter".into())
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GaBi Gas MMMA adapter: expected ORDERS 17110".into(),
                ));
            };
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let ((lf, nb), document) = super::message_parties(msg)
                .zip(super::document_number(msg))
                .ok_or_else(|| {
                    EngineError::Deserialization(
                        "ORDERS 17110 requires one BGM number and its addressed LF and GNB".into(),
                    )
                })?;
            let kopf = super::msb_eingang::orders_kopf(o);
            let monat = o
                .segments()
                .iter()
                .filter(|s| s.tag == "DTM")
                .find(|s| s.component_str(0, 0) == Some("273"))
                .and_then(|s| s.component_str(0, 1))
                .unwrap_or("")
                .to_owned();
            Ok(MmmaCommand::ReceiveAnforderung {
                anforderung: Anforderung {
                    lf: mako_engine::types::MarktpartnerCode::new(lf),
                    nb: mako_engine::types::MarktpartnerCode::new(nb),
                    dokumentennummer: document.to_owned(),
                    abo: kopf.leistung.unwrap_or_default(),
                    monat,
                    content_digest: super::msb_eingang::order_content_digest(o)?,
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}
