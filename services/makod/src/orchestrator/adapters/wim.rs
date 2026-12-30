//! WiM Strom adapter registries (Messstellenbetrieb, ESA Wertebestellung, INSRPT, Preise).
//!
//! Split out of the flat `adapters` module; shared helpers live in `super`.

use mako_engine::types::Sparte;

use super::*;
// ── WiM INVOIC billing (PID 31009 MSB-Rechnung) ───────────────────────────────

/// Build an [`AdapterRegistry`] for [`WimInvoicWorkflow`].
///
/// Extracts INVOIC fields to construct a [`InvoicCommand::ReceiveInvoic`]
/// for the WiM Strom MSB-Rechnung (PID 31009). This PID is explicitly excluded
/// from `mako-gpke`'s GPKE_INVOIC_PIDS. (The WiM-Rechnung 31003 is the separate
/// MSBA → MSBN invoice and runs in **both** Sparten — WiM Strom Teil 1 and AWH
/// WiM Gas 2.0 — through `mako-wim`, which is not split per Sparte.)
#[must_use]
pub fn wim_invoic_registry() -> AdapterRegistry<WimInvoicWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for WiM Rechnung adapter".into())
            })?;

            let AnyMessage::Invoic(inv) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Rechnung adapter: expected INVOIC message".into(),
                ));
            };

            let pid = edi_energy::EdiEnergyMessage::detect_pruefidentifikator(inv)
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Rechnung adapter: no Prüfidentifikator in the INVOIC ({e})"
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

// ── WiM billing — REMADV payment advice (PIDs 33001–33004) ────────────────────

/// The original assignment (UTILMD AHB Strom 2.2 ch. 10.3 pp. 736–737, Gas 1.2 ch. 6.3 pp. 260–261).
#[must_use = "only an unambiguous original instruction can establish the obligation"]
pub(crate) fn commissioning_instruction(
    msg: &AnyMessage,
) -> Result<mako_wim::commissioning::Commitment, EngineError> {
    let bad = || {
        EngineError::Deserialization(
            "the gMSB inquiry requires one addressed NB transaction, Messlokation and assignment end".into(),
        )
    };
    let AnyMessage::Utilmd(u) = msg else {
        return Err(bad());
    };
    let [tx] = u.transactions() else {
        return Err(bad());
    };
    if tx.ide.qualifier != "24" {
        return Err(bad());
    }
    let track = super::utilmd_sparte(u);
    let (sector, qualifier) = match track {
        mako_fristen::Sparte::Strom => (mako_engine::types::Sparte::Strom, "Z17"),
        mako_fristen::Sparte::Gas => (mako_engine::types::Sparte::Gas, "172"),
    };
    if msg
        .detect_pruefidentifikator()
        .ok()
        .and_then(|p| mako_wim::geraetewechsel::wim_sparte(p.as_u32()))
        != Some(sector)
    {
        return Err(bad());
    }
    let (nb, gmsb) = super::message_parties(msg).ok_or_else(bad)?;
    if nb == gmsb {
        return Err(bad());
    }
    let mut melos = tx.locations.iter().filter(|loc| loc.qualifier == qualifier);
    let melo = melos
        .next()
        .and_then(|loc| loc.location_id.as_deref())
        .filter(|id| !id.is_empty() && melos.next().is_none())
        .ok_or_else(bad)?;
    let mut dates = tx.dtm.iter().filter(|d| d.qualifier == "76");
    let d = dates
        .next()
        .filter(|d| {
            d.format.as_deref() == Some("303")
                && d.value_str().is_some_and(|v| v.ends_with("+00"))
                && dates.next().is_none()
        })
        .ok_or_else(bad)?;
    let instant = super::parse_dtm_datetime(d.value_str().ok_or_else(bad)?, d.format.as_deref())
        .ok_or_else(bad)?;
    let assignment_end = mako_fristen::tag_des_beginns(instant, track).map_err(|_| bad())?;
    let transaction = tx
        .vorgangsnummer()
        .filter(|v| !v.is_empty())
        .ok_or_else(bad)?;
    Ok(mako_wim::commissioning::Commitment {
        document: super::document_number(msg).ok_or_else(bad)?.to_owned(),
        sector,
        nb: MarktpartnerCode::new(nb),
        gmsb: MarktpartnerCode::new(gmsb),
        melo: MeLo::new(melo),
        transaction: transaction.to_owned(),
        assignment_end,
    })
}

/// Read the payer’s payment advice for an issued invoice.
#[must_use]
pub fn wim_invoic_remadv_registry() -> AdapterRegistry<WimInvoicWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(is_known_fv, invoice_payment_command));
    registry
}

// ── WiM billing — COMDIS payment rejection (PID 29001) ────────────────────────

/// Read the issuer’s correctness notice for a disputed invoice.
#[must_use]
pub fn wim_invoic_comdis_registry() -> AdapterRegistry<WimInvoicWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(is_known_fv, invoice_correctness_command));
    registry
}

// ── WiM Ersteinbau eines iMS (PIDs 21029, 21030, 21031) ──────────────────────

/// Index of received announcements addressed to this local party at the Messlokation.
pub(crate) fn announcement_location(receiver: &str, melo: &str) -> String {
    format!("ersteinbau-location:{receiver}:{melo}")
}

pub(super) fn single_iftsta_segment<'a>(
    msg: &'a edi_energy::messages::iftsta::IftstaMessage,
    tag: &str,
    qualifier: Option<&str>,
) -> Option<&'a edifact::OwnedSegment> {
    let mut segments = msg
        .segments()
        .iter()
        .filter(|s| s.tag == tag && qualifier.is_none_or(|q| s.component_str(0, 0) == Some(q)));
    let one = segments.next()?;
    segments.next().is_none().then_some(one)
}

pub(crate) fn single_iftsta_location(
    msg: &edi_energy::messages::iftsta::IftstaMessage,
) -> Option<&str> {
    let loc = single_iftsta_segment(msg, "LOC", None)?;
    if loc.component_str(0, 0) != Some("172") {
        return None;
    }
    loc.component_str(1, 0).filter(|id| !id.is_empty())
}

pub(crate) fn iftsta_parties(
    msg: &edi_energy::messages::iftsta::IftstaMessage,
) -> Option<(&str, &str)> {
    let party = |q| {
        single_iftsta_segment(msg, "NAD", Some(q))?
            .component_str(1, 0)
            .filter(|id| !id.is_empty())
    };
    Some((party("MS")?, party("MR")?))
}

pub(crate) fn iftsta_answer_ref(
    msg: &edi_energy::messages::iftsta::IftstaMessage,
) -> Option<mako_wim::geraetewechsel::IftstaReferenz> {
    let value = |q| {
        single_iftsta_segment(msg, "RFF", Some(q))?
            .component_str(0, 1)
            .filter(|v| !v.is_empty())
    };
    Some(mako_wim::geraetewechsel::IftstaReferenz {
        dokumentennummer: value("ACW")?.to_owned(),
        vorgangsnummer: value("ADY")?.to_owned(),
    })
}

/// IFTSTA AHB 2.1 ch. 6.1–6.5 limits the references to the SG15 of one SG14 CNI.
pub(crate) fn device_status(
    msg: &edi_energy::messages::iftsta::IftstaMessage,
    pid: u32,
    recipient_role: Option<&str>,
    received_at: time::OffsetDateTime,
    sector: Option<mako_engine::types::Sparte>,
) -> Option<mako_wim::geraetewechsel::StatusNotice> {
    if pid == 21007 && !matches!(recipient_role, Some("LF" | "MSB"))
        || matches!(pid, 21015 | 21018 | 21036) && recipient_role != Some("MSB")
    {
        return None;
    }
    let (category, code) = match pid {
        21007 => ("Z10", "209"),
        21009 | 21011 | 21013 => ("Z10", "Z13"),
        21010 | 21012 | 21015 | 21018 => ("Z10", "Z14"),
        21036 => ("Z26", "Z35"),
        _ => return None,
    };
    let segments = msg.segments();
    let index = |tag: &str| segments.iter().position(|s| s.tag == tag);
    let at = index("CNI")?;
    let loc = index("LOC")?;
    let sts = index("STS")?;
    let status = single_iftsta_segment(msg, "STS", None)?;
    if !(index("BGM")? < at && at < loc && loc < sts)
        || status.component_str(0, 0) != Some(category)
        || status.component_str(1, 0) != Some(code)
        || (pid == 21013 && status.component_str(2, 0) != Some("E17"))
    {
        return None;
    }
    if segments[..at].iter().any(|s| s.tag == "RFF")
        || segments[at..]
            .iter()
            .any(|s| s.tag == "NAD" && matches!(s.component_str(0, 0), Some("MS" | "MR")))
    {
        return None;
    }
    let document = super::iftsta_referenz(msg)?;
    let location = MeLo::new(single_iftsta_location(msg)?);
    let mut scoped = segments[sts + 1..].iter().take_while(|s| s.tag == "RFF");
    let mut reference = |q: &str| {
        let s = scoped.next()?;
        if s.component_str(0, 0) != Some(q) {
            return None;
        }
        s.component_str(0, 1).filter(|v| !v.trim().is_empty())
    };
    if reference("Z13")?.parse::<u32>().ok()? != pid {
        return None;
    }
    let (original_document, original_transaction, expected) = match pid {
        21011 | 21012 => (
            Some(reference("ACW")?.to_owned()),
            Some(reference("ADY")?.to_owned()),
            3,
        ),
        21007 if recipient_role == Some("LF") => (None, Some(reference("TN")?.to_owned()), 2),
        _ => (None, None, 1),
    };
    if segments.iter().filter(|s| s.tag == "RFF").count() != expected {
        return None;
    }
    // IFTSTA AHB 2.1 ch. 6.5: SG15 DTM+293 is the removal instant.
    let removal = if pid == 21036 {
        let dtm = single_iftsta_segment(msg, "DTM", Some("293"))?;
        let value = dtm.component_str(0, 1)?;
        if segments.get(sts + 1 + expected) != Some(dtm)
            || dtm.component_str(0, 2) != Some("303")
            || !value.ends_with("+00")
        {
            return None;
        }
        let removed_at = super::parse_dtm_datetime(value, Some("303"))?;
        let issued = single_iftsta_segment(msg, "DTM", Some("137"))?;
        if !segments[..at].contains(issued)
            || removed_at > super::dtm_instant(&segments[..at], "137")?
        {
            return None;
        }
        Some(mako_wim::geraetewechsel::RemovalNotice::from_receipt(
            removed_at,
            received_at,
            sector,
        )?)
    } else {
        None
    };
    Some(mako_wim::geraetewechsel::StatusNotice {
        removal,
        location,
        document,
        original_document,
        original_transaction,
    })
}

/// The addressed wMSB step-6 IFTSTA (WiM Teil 1, Kap. 3.5.2 Nr. 6, p. 63; IFTSTA AHB 2.1, Kap. 6.4).
pub(crate) fn wmsb_failure(
    msg: &edi_energy::messages::iftsta::IftstaMessage,
    received_on: time::Date,
) -> Option<mako_wim::ersteinbau::WmsbFailure> {
    let segments = msg.segments();
    let consignment = segments.iter().position(|s| s.tag == "CNI")?;
    let header = &segments[..consignment];
    let [cni, location, status, reference] = segments.get(consignment..consignment + 4)? else {
        return None;
    };
    if cni.component_str(0, 0) != Some("1")
        || location.tag != "LOC"
        || location.component_str(0, 0) != Some("172")
        || status.tag != "STS"
        || reference.tag != "RFF"
        || reference.component_str(0, 0) != Some("Z13")
        || reference.component_str(0, 1) != Some("21027")
        || !header
            .iter()
            .any(|s| s.tag == "BGM" && s.component_str(0, 0) == Some("Z09"))
        || header
            .iter()
            .filter(|s| s.tag == "NAD" && matches!(s.component_str(0, 0), Some("MR" | "MS")))
            .count()
            != 2
        || single_iftsta_segment(msg, "RFF", None).is_none()
    {
        return None;
    }
    let reason = msg.unlisted_status_reason("Z15", "Z13")?;
    if !mako_wim::ersteinbau::SCHEITERN_GRUENDE.contains(&reason) {
        return None;
    }
    Some(mako_wim::ersteinbau::WmsbFailure {
        reference: mako_wim::geraetewechsel::IftstaReferenz {
            dokumentennummer: single_iftsta_segment(msg, "BGM", None)?
                .component_str(1, 0)?
                .to_owned(),
            vorgangsnummer: single_iftsta_segment(msg, "CNI", None)?
                .component_str(0, 0)?
                .to_owned(),
        },
        reason: reason.into(),
        received_on,
    })
}

/// Build an [`AdapterRegistry`] for [`mako_wim::ersteinbau::WimErsteinbauWorkflow`].
///
/// WiM Strom Teil 1 Kap. 3.5. Three IFTSTA Prüfidentifikatoren, and the
/// direction is what separates them: 21029 is the gMSB's Vorabinformation and
/// opens the Vorgang, 21030/21031 are the wMSB's answer under `E_0233` and
/// close it.
///
/// The Antwortcode rides `SG4 STS` on the answer legs. It is read here rather
/// than defaulted, because `E_0233` `A04` („noch keine Aussage möglich") and
/// `A01`/`A02` are all Ablehnungen on the same PID and only the code says
/// which — an answer whose code we cannot read is a `ReceiveAntwort` with the
/// PID's own meaning and nothing more.
#[must_use]
pub fn wim_ersteinbau_registry(
    rolle: &'static str,
) -> AdapterRegistry<mako_wim::ersteinbau::WimErsteinbauWorkflow> {
    use mako_wim::ersteinbau::{ErsteinbauCommand, VORABINFORMATION_PID};

    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Ersteinbau adapter".into(),
                )
            })?;
            let AnyMessage::Iftsta(i) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Ersteinbau adapter: expected IFTSTA (PIDs 21029/21030/21031)".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Ersteinbau adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (sender, receiver) = iftsta_parties(i).ok_or_else(|| {
                EngineError::Deserialization("Ersteinbau requires one NAD+MS and one NAD+MR".into())
            })?;
            let sender = MarktpartnerCode::new(sender);
            let receiver = MarktpartnerCode::new(receiver);

            if pid.as_u32() == VORABINFORMATION_PID {
                use mako_wim::ersteinbau::Informationsempfaenger;
                let information_an = match rolle {
                    "LF" => {
                        let rff = |q| {
                            single_iftsta_segment(i, "RFF", Some(q))?
                                .component_str(0, 1)
                                .filter(|s| !s.is_empty())
                        };
                        let malo = rff("AVE")
                            .and_then(|s| s.parse::<rubo4e::identifiers::MaloId>().ok())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "LF notice requires one RFF+AVE Marktlokation".into(),
                                )
                            })?;
                        let mut prices = i.segments().iter().filter(|s| {
                            s.tag == "RFF" && matches!(s.component_str(0, 0), Some("Z17" | "Z45"))
                        });
                        let price = prices
                            .next()
                            .filter(|_| prices.next().is_none())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "LF notice requires one Z17 or Z45 price reference".into(),
                                )
                            })?;
                        let value = price
                            .component_str(0, 1)
                            .filter(|v| !v.is_empty())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "LF notice price reference is empty".into(),
                                )
                            })?;
                        let preisreferenz = if price.component_str(0, 0) == Some("Z17") {
                            mako_engine::types::Preisreferenz::Preisschluesselstamm(value.into())
                        } else {
                            mako_engine::types::Preisreferenz::ArtikelId(value.into())
                        };
                        Some(Informationsempfaenger::Lieferant {
                            malo: mako_engine::types::MaLo::new(malo.to_string()),
                            preisreferenz,
                        })
                    }
                    "NB" => Some(Informationsempfaenger::Netzbetreiber),
                    "MSB" => None,
                    _ => {
                        return Err(EngineError::Deserialization(
                            "unsupported Ersteinbau recipient".into(),
                        ));
                    }
                };
                let report = super::ahb_pruefung(msg).ok_or_else(|| {
                    EngineError::Deserialization("Ersteinbau profile unavailable".into())
                })?;
                let validation_passed = report.is_valid();
                let validation_errors = report.errors().iter().map(ToString::to_string).collect();
                return Ok(ErsteinbauCommand::ReceiveVorabinformation {
                    pid,
                    gmsb: sender,
                    empfaenger: receiver,
                    information_an,
                    melo_id: mako_engine::types::MeLo::new(
                        super::iftsta_location(i).unwrap_or_default(),
                    ),
                    // `SG15 DTM+76` — the planned Umstellungszeitpunkt the
                    // 3-Monats-Vorlauffrist of Kap. 3.5.2 Nr. 1 is measured
                    // against (`102` `CCYYMMDD`, IFTSTA AHB 2.1 Kap. 6.7).
                    umstellungszeitpunkt: i
                        .dtm()
                        .iter()
                        .find(|d| d.qualifier == "76")
                        .and_then(|d| d.value.as_deref())
                        .and_then(|v| {
                            time::Date::parse(
                                v,
                                time::macros::format_description!("[year][month][day]"),
                            )
                            .ok()
                        })
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "21029 requires a valid DTM+76 date".into(),
                            )
                        })?,
                    message_ref: MessageRef::new(msg.message_ref()),
                    // `BGM` DE 1004 and `SG14 CNI` DE 1490 — what the
                    // 21030/21031 name in `SG15 RFF+ACW` / `RFF+ADY`.
                    referenz: {
                        let value = |tag, pos| {
                            single_iftsta_segment(i, tag, None)?
                                .component_str(pos, 0)
                                .filter(|v| !v.is_empty())
                        };
                        let (Some(doc), Some(cni)) = (value("BGM", 1), value("CNI", 0)) else {
                            return Err(EngineError::Deserialization(
                                "21029 requires one BGM and CNI reference".into(),
                            ));
                        };
                        mako_wim::geraetewechsel::IftstaReferenz {
                            dokumentennummer: doc.into(),
                            vorgangsnummer: cni.into(),
                        }
                    },
                    validation_passed,
                    validation_errors,
                });
            }

            // 21030/21031 — the wMSB's answer arriving at this party, the
            // gMSB (WiM Teil 1 Kap. 3.5.2 Nr. 2). It is recorded, never
            // answered: `DispatchAntwort` is the wMSB's own outbound answer and
            // would address an IFTSTA to the gMSB, i.e. to this party. The
            // workflow refuses a code whose cluster contradicts the PID (IFTSTA
            // AHB 2.1 Kap. 6.7 Bedingungen [47]/[48]).
            // The `E_0233` code is the whole answer, and three of the four ride
            // one PID: an answer without one is refused, never read as a
            // default Zustimmung or Ablehnung.
            let expected = if pid.as_u32() == mako_wim::ersteinbau::ZUSTIMMUNG_PID {
                "Z30"
            } else {
                "Z31"
            };
            let antwort_code = super::ersteinbau_status(i, expected)
                .filter(|s| s.component_str(2, 1) == Some("E_0233"))
                .and_then(|s| s.component_str(2, 0))
                .filter(|code| !code.is_empty())
                .ok_or_else(|| {
                    EngineError::Deserialization(format!(
                        "IFTSTA {pid} requires one iMS Antwortcode from E_0233"
                    ))
                })?
                .to_owned();
            let report = super::ahb_pruefung(msg).ok_or_else(|| {
                EngineError::Deserialization("Ersteinbau answer profile unavailable".into())
            })?;
            if !report.is_valid() {
                return Err(EngineError::Deserialization(format!(
                    "invalid Ersteinbau answer: {:?}",
                    report.errors()
                )));
            }
            Ok(ErsteinbauCommand::ReceiveAntwort {
                referenz: iftsta_answer_ref(i).ok_or_else(|| {
                    EngineError::Deserialization(
                        "Ersteinbau answer requires one ACW and ADY reference".into(),
                    )
                })?,
                wmsb: sender,
                gmsb: receiver,
                pid,
                antwort_code,
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── WiM Messstellenbetrieb (PIDs 55039, 55042, 55051, 55168) ──────────────────────────

/// Build an [`AdapterRegistry`] for [`WimDeviceChangeWorkflow`].
#[must_use]
pub fn wim_registry(received_at: time::OffsetDateTime) -> AdapterRegistry<WimDeviceChangeWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for WiM adapter".into())
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                // IFTSTA status messages (PIDs 21009–21018) are also routed to
                // the wim-device-change workflow. Handle them here.
                if let AnyMessage::Iftsta(_) = msg {
                    return build_wim_iftsta_command(msg, received_at);
                }
                return Err(EngineError::Deserialization(
                    "WiM adapter: expected UTILMD or IFTSTA message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!("WiM adapter: PID detection failed: {e}"))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            if let Some((request, confirmed)) = mako_wim::antwort_pid_meaning(pid.as_u32()) {
                // UTILMD AHB Strom 2.2 ch. 10.1–10.4 and Gas 1.2 ch. 6.1–6.5.
                let code = u.transactions().first().and_then(|tx| {
                    let count = tx.sts.iter().filter(|s| s.category.as_deref() == Some("E01")).count();
                    let decision = tx.antwort().filter(|_| count == 1)?;
                    let tree = mako_wim::geraetewechsel::wim_ebd(request)?;
                    let code = mako_pruefung::codes::lookup(tree, &decision.code)?;
                    (code.wire_codeliste() == decision.codeliste.as_deref()
                        && code.ist_zustimmung() == Some(confirmed)).then_some(code)
                }).ok_or_else(|| EngineError::Deserialization(format!(
                    "WiM answer {pid} requires one SG4 STS+E01 decision from its published Codeliste"
                )))?;
                let confirmed_date = if matches!(pid.as_u32(), 55_043 | 44_043) {
                    let mut dates = u.transactions().iter().flat_map(|t| &t.dtm).filter(|dtm| {
                        dtm.qualifier == edi_energy::utilmd_codes::dtm::LEISTUNGSBEGINN_GEPLANT
                    });
                    let date = dates.next().filter(|dtm| {
                        dtm.format.as_deref() == Some("303")
                            && dtm.value.as_deref().is_some_and(|v| v.ends_with("+00"))
                    });
                    if date.is_none() || dates.next().is_some() {
                        return Err(EngineError::Deserialization(
                            "assignment confirmation requires one UTC DTM+76 in format 303".into(),
                        ));
                    }
                    date
                } else {
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::LEISTUNGSBEGINN_GEPLANT,
                    )
                };
                return Ok(DeviceChangeCommand::ReceiveAntwort {
                    pid,
                    sender: MarktpartnerCode::new(
                        u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                    ),
                    message_ref: MessageRef::new(msg.message_ref()),
                    reason: (!confirmed).then(|| code.bedeutung.to_owned()),
                    bestaetigter_termin: super::prozesstag(
                        confirmed_date,
                        super::utilmd_sparte(u),
                    )?,
                });
            }

            // UTILMD 44183 „Ende MSB von NB" informs and asks nothing: no
            // Status der Antwort, no answer PID (AWH WiM Gas 2.0 Kap. 3.7,
            // UTILMD AHB Gas 1.2 Kap. 6.4). It takes the same path as the
            // IFTSTA Statusmeldungen rather than the MSB-Wechsel one, which
            // would look for an Antwortfrist the Anwendungsfall does not state.
            if pid.as_u32() == mako_wim::geraetewechsel::ENDE_MSB_VOM_NB_PID {
                return Ok(DeviceChangeCommand::ReceiveInformation {
                    status: None,
                    pid,
                    sender: MarktpartnerCode::new(
                        u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                    ),
                    receiver: MarktpartnerCode::new(
                        u.receiver()
                            .and_then(|n| n.party_id.as_deref())
                            .unwrap_or(""),
                    ),
                    message_ref: MessageRef::new(msg.message_ref()),
                    validation_passed,
                    validation_errors,
                });
            }

            // WiM uses MeLo (Messlokation) as the object ID.
            let melo_id = MeLo::new(
                u.transactions()
                    .first()
                    .and_then(|t| {
                        t.messlokation()
                            .or_else(|| t.meldepunkt())
                            .or_else(|| t.marktlokation())
                    })
                    .unwrap_or(""),
            );
            // RFF+MG identifies the meter, or on an MSB-Wechsel order the
            // Zähleinrichtungsdaten (SG8 SEQ+Z03 SG10 CAV+Z30). RFF+Z13
            // identifies the process.
            let device_id = DeviceId::new(
                u.transactions()
                    .first()
                    .and_then(|t| {
                        t.sequences
                            .iter()
                            .flat_map(|seq| &seq.references)
                            .find(|r| r.qualifier == "MG")
                            .and_then(|r| r.reference.as_deref())
                            .or_else(|| t.sequences.iter().find_map(|seq| seq.value("Z30")))
                    })
                    .unwrap_or(""),
            );

            Ok(DeviceChangeCommand::ReceiveUtilmd {
                // `DTM+471` and no `DTM+93`: the Kündigung asks for the next
                // possible date, and is confirmed where a fixed one is refused
                // (WiM Teil 1 Kap. 2.2.1).
                naechstmoeglich: {
                    use edi_energy::utilmd_codes::dtm;
                    let states = |q| {
                        super::sg4_dtm(u.transactions().first(), q)
                            .is_some_and(|d| d.value.is_some())
                    };
                    states(dtm::ENDE_NAECHSTMOEGLICH) && !states(dtm::ENDE_ZUM)
                },
                beauftragung: msg.segments().iter().any(|s| {
                    s.tag == "AGR"
                        && s.component_str(0, 0) == Some("9")
                        && s.component_str(0, 1) == Some("Z04")
                }),

                document_number: super::document_number(msg).unwrap_or_default().to_owned(),
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                melo_id,
                device_id,
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                // `IDE+24` DE 7402 — the Vorgangsnummer the answer must echo.
                // Not `msg.message_ref()`: one interchange can carry several
                // Vorgänge, so the UNH reference would correlate a Bestätigung
                // to whichever of them happened to be first.
                vorgangsnummer: u
                    .transactions()
                    .first()
                    .and_then(|t| t.vorgangsnummer())
                    .map(ToOwned::to_owned),
                // The requested Zuordnungsbeginn resp. -ende. Which `SG4 DTM`
                // qualifier carries it depends on the Anwendungsfall: `76`
                // (Lieferdatum/-zeit, geplant) on an Anmeldung and a
                // Verpflichtungsanfrage, `93` (Datum Vertragsende) XOR `471`
                // (Ende zum nächstmöglichem Termin) on a Kündigung and an Ende
                // MSB. Looking only for `76` left every Kündigung and every
                // Abmeldung with no process date, and with it no
                // Vorlauffrist-Prüfung and no date for the answer to confirm.
                process_date: {
                    use edi_energy::utilmd_codes::dtm;
                    let first = u.transactions().first();
                    super::prozesstag(
                        [
                            dtm::LEISTUNGSBEGINN_GEPLANT,
                            dtm::ENDE_ZUM,
                            dtm::ENDE_NAECHSTMOEGLICH,
                            dtm::BEGINN_ZUM,
                        ]
                        .into_iter()
                        .find_map(|q| super::sg4_dtm(first, q).filter(|d| d.value.is_some())),
                        super::utilmd_sparte(u),
                    )?
                },
                // `SG4 STS+7` DE 9013 — Muss on every WiM MSB-Wechsel PID, and
                // the answer echoes it.
                transaktionsgrund: u
                    .transactions()
                    .first()
                    .and_then(|t| t.transaktionsgrund())
                    .map(|g| g.grund),
                validation_passed,
                validation_errors,
                received_at,
            })
        },
    ));
    registry
}

// ── WiM Steuerungsauftrag — REST-only, no EDIFACT adapter ───────────────────
//
// `WimSteuerungsauftragWorkflow` is driven exclusively through the
// BDEW API-Webdienste Strom `controlMeasuresV1` REST channel. It has no
// EDIFACT Prüfidentifikator and receives no AS4 inbound messages.
// No `AdapterRegistry` is registered for this workflow; commands are
// constructed in `energy-api` and submitted directly.

// ── WiM Geräteübernahme (PIDs 17001, 17009) ──────────────────────────────────

/// Build an [`AdapterRegistry`] for [`WimGeraeteubernahmeWorkflow`].
///
/// Handles the two ORDERS PIDs this workflow answers, in both Sparten:
/// `17001` (Bestellung Geräteübernahme) and `17009` (Anzeige
/// Gerätewechselabsicht), both MSBN → MSBA.
///
/// **17002 is not one of them.** „Weiterverpflichtung" is NB → MSBA with its
/// own Frist and Entscheidungsbaum — [`wim_weiterverpflichtung_registry`].
///
/// `sparte` comes from the interchange recipient's MP-ID: ORDERS and ORDRSP are
/// Sparte-neutral AHBs, so it is the only thing that tells `E_0247` from
/// `E_2011` and `S_0067` from `G_0061`.
///
/// The MeLo ID is extracted from the `IDE` segment (element 1, component 0),
/// the Gerätenummer from the first `RFF` segment's reference value.
#[must_use]
pub fn wim_geraeteubernahme_registry(
    received_at: time::OffsetDateTime,
    sparte: mako_engine::types::Sparte,
) -> AdapterRegistry<WimGeraeteubernahmeWorkflow> {
    use mako_wim::geraeteubernahme::Bestellbezug;

    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Geräteübernahme adapter".into(),
                )
            })?;

            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Geräteübernahme adapter: expected ORDERS message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Geräteübernahme adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            let sender =
                MarktpartnerCode::new(o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""));
            let receiver = MarktpartnerCode::new(
                o.receiver()
                    .and_then(|n| n.party_id.as_deref())
                    .unwrap_or(""),
            );
            let document_date = o
                .dtm()
                .iter()
                .find(|d| d.is_document_date())
                .and_then(|d| super::parse_dtm_datetime(d.value_str()?, d.format.as_deref()))
                .and_then(|at| {
                    at.format(time::macros::format_description!(
                        "[year][month][day][hour][minute]"
                    ))
                    .ok()
                });
            let message_ref = MessageRef::new(msg.message_ref());
            // `BGM` DE 1004 — the ORDRSP names the ORDERS by it in `SG1 RFF+ON`
            // (ORDRSP AHB 1.1b Hinweise `[518]`, `[535]`). It is Muss in the
            // ORDERS, so an absent one has already failed `validation_passed`.
            let orders_nummer = o
                .bgm()
                .and_then(|b| b.document_id.as_deref())
                .unwrap_or("")
                .to_owned();

            let references = |qualifier| {
                o.segments()
                    .iter()
                    .filter(move |s| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier))
                    .filter_map(|s| s.component_str(0, 1).filter(|v| !v.is_empty()))
            };
            let bezug = match pid.as_u32() {
                17001 => Bestellbezug::Angebot {
                    angebotsnummer: references("AAG").next().map(str::to_owned),
                    positionen: references("Z03").map(str::to_owned).collect(),
                },
                17009 => Bestellbezug::Wechsel {
                    melo_id: o
                        .segments()
                        .iter()
                        .find(|s| s.tag == "LOC" && s.element_str(0) == Some("172"))
                        .and_then(|s| s.component_str(1, 0))
                        .filter(|v| !v.is_empty())
                        .map(MeLo::new),
                    geraetenummern: references("Z09").map(DeviceId::new).collect(),
                },
                other => {
                    return Err(EngineError::Deserialization(format!(
                        "unsupported Geräteübernahme PID {other}"
                    )));
                }
            };
            // The date the order turns on: the Übernahmezeitpunkt on a 17001,
            // the Gerätewechseltermin on a 17009. Both ride `DTM+203`
            // („Ausführungsdatum/-zeit"), a `303` day boundary — `[UB3]` on
            // 17001, ORDERS AHB 1.1b Kap. 4.9.2 — read back as the German day
            // it begins in the recipient's Sparte. `DTM+137` is the document
            // date and is never the process date.
            let termin = super::prozesstag(
                o.dtm().iter().find(|d| d.qualifier == "203"),
                match sparte {
                    mako_engine::types::Sparte::Strom => mako_fristen::Sparte::Strom,
                    mako_engine::types::Sparte::Gas => mako_fristen::Sparte::Gas,
                },
            )?;
            Ok(GeraeteubernahmeCommand::ReceiveOrders {
                content_digest: super::msb_eingang::order_content_digest(o)?,
                pid,
                sender,
                receiver,
                bezug,
                document_date,
                termin,
                message_ref,
                orders_nummer,
                validation_passed,
                validation_errors,
                sparte,
                received_at,
            })
        },
    ));
    registry
}

// ── WiM Preisanfrage REQOTE (PIDs 35001/35002/35004/35005) ────────────────────────────────

pub(crate) fn commercial_refusal(
    msg: &AnyMessage,
) -> Result<mako_wim::preisanfrage::PriceRequestRefusal, EngineError> {
    let refusal =
        crate::orchestrator::market_reference::quotation_refusal(msg).ok_or_else(|| {
            EngineError::Deserialization("expected one addressed IFTSTA request refusal".into())
        })?;
    let digest = super::message_content_digest(
        msg.detect_release()
            .map_err(|e| EngineError::Deserialization(e.to_string()))?
            .as_str(),
        msg.segments(),
    )?;
    Ok(mako_wim::preisanfrage::PriceRequestRefusal {
        digest: Some(digest),
        ..refusal.into()
    })
}

/// Business evidence from one incoming commercial REQOTE, QUOTES or IFTSTA.
fn commercial_quotation_command(
    msg: &AnyMessage,
    received_at: time::OffsetDateTime,
) -> Result<PreisanfrageCommand, EngineError> {
    use mako_engine::marktrolle::Marktrolle::{self, Lf, Nb};
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|e| EngineError::Deserialization(e.to_string()))
        .and_then(convert_pid)?;
    if pid.as_u32() == 21033 {
        return commercial_refusal(msg).map(PreisanfrageCommand::ReceiveRefusal);
    }
    let digest = super::message_content_digest(
        msg.detect_release()
            .map_err(|e| EngineError::Deserialization(e.to_string()))?
            .as_str(),
        msg.segments(),
    )?;
    let (sender, receiver, location) =
        crate::orchestrator::market_reference::quotation_parties_location(msg).ok_or_else(
            || {
                EngineError::Deserialization(
                    "quotation requires both parties and the addressed location".into(),
                )
            },
        )?;
    let document = super::document_number(msg).ok_or_else(|| {
        EngineError::Deserialization("quotation requires its BGM document number".into())
    })?;
    match msg {
        AnyMessage::Reqote(request) => {
            let known_sender = msg
                .partner_context()
                .and_then(|f| f.sender.role.as_deref())
                .and_then(Marktrolle::from_code);
            let requester_role = match (
                pid.as_u32(),
                request.bgm().map(|b| b.document_code.as_str()),
            ) {
                (35002, _) | (35004, Some("Z82")) => Some(Lf),
                (35004, Some("Z74")) => Some(Nb),
                (35005, _) => known_sender.filter(|r| matches!(r, Lf | Nb)),
                _ => None,
            };
            if known_sender
                .zip(requester_role)
                .is_some_and(|(known, role)| known != role)
                || pid.as_u32() == 35005 && known_sender.is_some() && requester_role.is_none()
            {
                return Err(EngineError::Deserialization(
                    "the requester role disagrees with the addressed message".into(),
                ));
            }
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            Ok(PreisanfrageCommand::ReceiveReqote {
                requester_role,
                received_at,
                original: mako_wim::preisanfrage::PriceRequestReference {
                    document: MessageRef::new(document),
                    location: location.into(),
                },
                digest,
                pid,
                sender: MarktpartnerCode::new(sender),
                receiver: MarktpartnerCode::new(receiver),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        }
        AnyMessage::Quotes(_) => Ok(PreisanfrageCommand::ReceiveAngebot {
            backend_values: edi_energy::builders::quotation_backend_values(msg.segments()),
            pid,
            digest,
            location: location.into(),
            message_ref: MessageRef::new(document),
        }),
        _ => Err(EngineError::Deserialization(
            "expected a quotation request, offer or refusal".into(),
        )),
    }
}

/// Adapt commercial requests and their addressed responses to the price workflow.
#[must_use]
pub fn wim_preisanfrage_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<WimPreisanfrageWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected a commercial quotation message".into())
            })?;
            commercial_quotation_command(msg, received_at)
        },
    ));
    registry
}

// ── WiM ESA Wertebestellung (REQOTE 35003 / ORDERS 17007 / ORDCHG 39002) ─────

/// A subscription addresses one catalogue product on its published delivery path.
fn requested_product(msg: &AnyMessage) -> Result<&'static mako_wim::esa::Messprodukt, EngineError> {
    let invalid = || {
        EngineError::Deserialization(
            "expected one requested Messprodukt in its Z67 or Z68 line".into(),
        )
    };
    let mut lines = msg.segments().split(|s| s.tag == "LIN");
    lines.next();
    let line = lines.next().ok_or_else(invalid)?;
    let mut products = line
        .iter()
        .take_while(|s| s.tag != "UNS")
        .filter(|s| s.is("PIA", "5") && s.component_str(1, 1) == Some("Z11"));
    let product = products
        .next()
        .and_then(|s| s.component_str(1, 0))
        .and_then(mako_wim::esa::messprodukt)
        .ok_or_else(invalid)?;
    let qualifier = msg
        .segments()
        .iter()
        .find(|s| s.tag == "LIN")
        .and_then(|s| s.element_str(1));
    if lines.next().is_some()
        || products.next().is_some()
        || qualifier != Some(product.weg.lin_code())
    {
        return Err(invalid());
    }
    Ok(product)
}

/// Read the selected Z68 line's delivery target (REQOTE MIG 1.3c, pp. 44–50).
fn smgw_target(
    segments: &[edifact::OwnedSegment],
    product: &str,
) -> Option<mako_wim::esa::SmgwZiel> {
    use mako_wim::esa::{Schwellwert, SmgwZiel};
    let mut lines = segments
        .iter()
        .enumerate()
        .filter(|(_, s)| s.tag == "LIN" && s.element_str(1) == Some("Z68"));
    let (start, _) = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let rest = &segments[start + 1..];
    let line = &rest[..rest
        .iter()
        .position(|s| s.tag == "LIN")
        .unwrap_or(rest.len())];
    if !line.iter().any(|s| {
        s.tag == "PIA"
            && s.element_str(0) == Some("5")
            && s.component_str(1, 0) == Some(product)
            && s.component_str(1, 1) == Some("Z11")
    }) {
        return None;
    }
    let text = |qualifier: &str| {
        let mut found = line
            .iter()
            .filter(|s| s.tag == "FTX" && s.element_str(0) == Some(qualifier));
        let value = found.next()?;
        found.next().is_none().then_some(value)
    };
    let endpoints = text("Z17")?.get_element(3)?;
    let mut parts = endpoints.components();
    let ipv4 = parts.next().filter(|s| !s.trim().is_empty())?;
    let ipv6 = parts.next().filter(|s| !s.trim().is_empty())?;
    if parts.any(|part| !part.is_empty()) {
        return None;
    }
    let schwellwerte = line
        .iter()
        .filter(|s| s.tag == "CCI" && s.element_str(0) == Some("Z60"))
        .map(|s| {
            Some(Schwellwert {
                position_code: s.component_str(2, 0).filter(|s| !s.is_empty())?.to_owned(),
                oberer: s.component_str(2, 3).filter(|s| !s.is_empty())?.to_owned(),
                unterer: s.component_str(2, 4).filter(|s| !s.is_empty())?.to_owned(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(SmgwZiel {
        uri_ipv4: ipv4.to_owned(),
        uri_ipv6: ipv6.to_owned(),
        zertifikat_aussteller: edi_energy::messages::segments::certificate_name(text("Z24")?)?,
        zertifikat_nutzer: edi_energy::messages::segments::certificate_name(text("Z23")?)?,
        schwellwerte,
    })
}

/// Read `SG2 AJT` — the published Antwortcode and the EBD it came from.
///
/// **Muss** on every ORDRSP that answers an ESA order (ORDRSP AHB 1.1b Kap. 4.15,
/// PIDs 19011–19014), and the only structured statement of what the answer
/// means: those four use cases publish no free-text segment at all. The one
/// `FTX` a conformant 19011 may carry is `SG27 FTX+Z27`, which holds the MSB's
/// **IP address** — reading that as a rejection reason recorded an IP where the
/// Antwortcode belonged, and left every 19012 with no reason at all.
///
/// `None` means the counterparty omitted a Muss segment, which the workflow
/// records rather than papering over.
fn extract_antwort(msg: &AnyMessage) -> Option<mako_wim::esa::Antwort> {
    let AnyMessage::Ordrsp(o) = msg else {
        return None;
    };
    o.ajt()
        .map(|a| mako_wim::esa::Antwort::new(a.antwortcode.clone(), a.ebd.clone()))
}

/// Read `SG27 FTX+Z27` (IP-Adresse) or `FTX+Z28` (IP-Range) off a confirming
/// ORDRSP 19011.
///
/// ORDRSP AHB 1.1b Kap. 4.15 conditions `[76]`/`[77]`: exactly one of the two is
/// **Muss** when the confirmed order named a Kapitel-4.6.2 product. It is the
/// source the ESA has to admit before the iMS can reach it, so a confirmed
/// SMGW subscription without it can never deliver.
fn extract_smgw_quelle(msg: &AnyMessage) -> Option<mako_wim::esa::SmgwQuelle> {
    msg.segments()
        .iter()
        .filter(|s| s.tag == "FTX")
        .find_map(|s| match s.component_str(0, 0) {
            // C108 sits at element 3 (`FTX+Z27+++<Adresse>`), and its
            // components are the repeated DE 4440 lines.
            Some("Z27") => Some(mako_wim::esa::SmgwQuelle::Adresse(
                s.component_str(3, 0)?.to_owned(),
            )),
            Some("Z28") => Some(mako_wim::esa::SmgwQuelle::Range {
                von: s.component_str(3, 0)?.to_owned(),
                bis: s.component_str(3, 1)?.to_owned(),
            }),
            _ => None,
        })
}

/// Read the free text of a given `FTX` DE 4451 qualifier.
///
/// C108 is the **fourth** element of `FTX` (4451, 4453, C107, C108) and
/// `component_str` indexes from zero, so the text is at 3; reading 4 addresses
/// DE 3453 (the language code) and yields `None` for every conformant message.
///
/// Qualified rather than „the first FTX": on a 19011 the first `FTX` is
/// `SG27 FTX+Z27`, the MSB's IP address.
fn esa_freitext(msg: &AnyMessage, qualifier: &str) -> Option<String> {
    msg.segments()
        .iter()
        .filter(|s| s.tag == "FTX" && s.component_str(0, 0) == Some(qualifier))
        .find_map(|s| s.component_str(3, 0))
        .map(str::to_owned)
}

/// Read a `DTM` whose DE 2380 is a **duration** and resolve it against the
/// document date of the message that states it.
///
/// `DTM+273` (Gültigkeitsdauer/Bindungsfrist) and `DTM+279` (Einrichtungs-
/// zeitspanne) both carry a count in DE 2380 and its unit in DE 2379 — `802`
/// Monat, `803` Woche, `804` Tag (QUOTES AHB 1.1a condition `[908]`). Parsed
/// as `CCYYMMDD` they find nothing at all.
///
/// The span runs from the MSB's `DTM+137` Dokumentendatum, so the same message
/// resolves to the same instant however long it waited in a queue and however
/// often it is replayed. Anchoring on arrival would hand a stale offer a fresh
/// Bindungsfrist.
fn extract_dauer(msg: &AnyMessage, qualifier: &str) -> Option<time::OffsetDateTime> {
    let document = msg
        .segments()
        .iter()
        .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137"))?;
    let anchor =
        super::parse_dtm_datetime(document.component_str(0, 1)?, document.component_str(0, 2))?;
    msg.segments()
        .iter()
        .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier))
        .and_then(|s| {
            let count: std::num::NonZeroU32 = s.component_str(0, 1)?.trim().parse().ok()?;
            let einheit = edi_energy::builders::DauerEinheit::from_code(s.component_str(0, 2)?)?;
            einheit.resolve_from(anchor, i64::from(count.get()))
        })
}

/// Parse the article prices and registers in QUOTES AHB 1.1a ch. 4.3, pp. 21–24.
fn extract_angebot(msg: &AnyMessage) -> Option<mako_wim::esa::Angebot> {
    use mako_wim::esa::{Angebot, Preisposition, Preistyp};

    let segs = msg.segments();
    // `SG4 CUX+2:EUR:4` — DE 6345 is the currency, component 1 of C504.
    let waehrung = segs
        .iter()
        .find(|s| s.tag == "CUX")
        .and_then(|s| s.component_str(0, 1))
        .map(str::to_owned);

    // `SG27 PIA+5+<OBIS>:SRW` — the registers the subscription will carry.
    let obis_kennzahlen: Vec<String> = segs
        .iter()
        .filter(|s| s.tag == "PIA" && s.component_str(0, 0) == Some("5"))
        .filter_map(|s| {
            let code = s.component_str(1, 0)?;
            (s.component_str(1, 1) == Some("SRW")).then(|| code.to_owned())
        })
        .collect();

    // One PRI per article in the same LIN. The Artikel-ID suffix identifies its price type.
    let mut preise = Vec::new();
    let mut articles = Vec::new();
    for seg in segs {
        match &*seg.tag {
            "LIN" if !articles.is_empty() => return None,
            "PIA" if seg.component_str(0, 0) == Some("Z02") => {
                let id = seg.component_str(1, 0)?;
                let kind = Preistyp::from_article(id)?;
                if seg.component_str(1, 1) != Some("Z09")
                    || articles.iter().any(|(t, _)| *t == kind)
                {
                    return None;
                }
                articles.push((kind, id));
            }
            "PRI" => {
                let kind = Preistyp::from_pri_code(seg.component_str(0, 3)?)?;
                let index = articles.iter().position(|(t, _)| *t == kind)?;
                let (_, id) = articles.remove(index);
                if seg.component_str(0, 0) != Some("CAL")
                    || seg.component_str(0, 4) != Some("1")
                    || seg.component_str(0, 5) != Some(kind.unit())
                {
                    return None;
                }
                preise.push(Preisposition {
                    artikel_id: id.to_owned(),
                    preistyp: kind,
                    betrag: seg.component_str(0, 1)?.to_owned(),
                    einheit: kind.unit().to_owned(),
                });
            }
            _ => {}
        }
    }

    articles.is_empty().then(|| Angebot {
        waehrung,
        preise,
        obis_kennzahlen,
        // `DTM+279` — „Erforderliche Zeitspanne zur Einrichtung der
        // Übermittlung von Werten ab Bestellung", a duration (Kann).
        einrichtung_bis: extract_dauer(msg, "279"),
    })
}

/// Read a `DTM` of the given DE 2005 qualifier as a German calendar date.
///
/// Kapitel 4 uses format `303` (`CCYYMMDDHHMMZZZ`) throughout, and a `303`
/// value is a UTC instant, so its leading eight digits are not the date. A
/// process date (`76`, `93`, `203`, `469`) is the instant its German day
/// begins (Allgemeine Festlegungen V6.1d Kap. 3.1) — the ESA is a Strom role,
/// so 00:00 Europe/Berlin — and is read back with
/// [`mako_fristen::tag_des_beginns`]; one that begins no day reads as absent,
/// never as the day it falls in. The document date `137` is a point in time
/// and reads as its Europe/Berlin date. A `102` value is the date itself; any
/// other format reads as absent.
fn extract_dtm_date(msg: &AnyMessage, qualifier: &str) -> Option<time::Date> {
    let segment = msg
        .segments()
        .iter()
        .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier))?;
    let value = segment.component_str(0, 1)?;
    let format = segment.component_str(0, 2);
    // Decoded by its own DE 2379: a format that names no instant (`203`, a
    // duration) reads as absent, never as `303`.
    let instant = super::parse_dtm_datetime(value, format)?;
    if format == Some("102") {
        return Some(instant.date());
    }
    if qualifier == "137" {
        return Some(mako_fristen::berlin_date(instant));
    }
    match mako_fristen::tag_des_beginns(instant, mako_fristen::Sparte::Strom) {
        Ok(day) => Some(day),
        Err(e) => {
            tracing::warn!(qualifier, value, error = %e, "ESA process date names no German day");
            None
        }
    }
}

/// Read `IMD++<7081>` — the Abonnement mode.
///
/// **Muss** on ORDERS 17007/17008 (ORDERS AHB 1.1b Kap. 4.15). DE 7081 sits in
/// C272, i.e. element 2 of the segment, with DE 7077 (element 1) empty.
pub(crate) fn order_mode(msg: &AnyMessage) -> Option<mako_wim::esa::Abonnement> {
    let mut modes = msg
        .segments()
        .iter()
        .take_while(|s| !matches!(s.tag.as_ref(), "RFF" | "NAD" | "LIN"))
        .filter(|s| s.tag == "IMD");
    let mode = mako_wim::esa::Abonnement::from_imd_code(modes.next()?.component_str(1, 0)?)?;
    modes.next().is_none().then_some(mode)
}

fn extract_abonnement(msg: &AnyMessage) -> Option<mako_wim::esa::Abonnement> {
    msg.segments()
        .iter()
        .filter(|s| s.tag == "IMD")
        .find_map(|s| mako_wim::esa::Abonnement::from_imd_code(s.component_str(1, 0)?))
}

/// Decode the order with the receipt instant captured at the ingest boundary.
#[must_use]
pub fn wim_wertebestellung_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<WimWertebestellungWorkflow> {
    use mako_wim::wertebestellung::{
        ABBESTELLUNG_PID, ANFRAGE_PID, BESTELLUNG_PID, STORNIERUNG_PID, WertebestellungCommand,
        Zustellquittung,
    };
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Wertebestellung adapter".into(),
                )
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Wertebestellung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());
            let quittung = Zustellquittung::positive(received_at);

            match pid {
                ANFRAGE_PID => {
                    let AnyMessage::Reqote(r) = msg else {
                        return Err(EngineError::Deserialization(
                            "WiM Wertebestellung adapter: PID 35003 expects a REQOTE".into(),
                        ));
                    };
                    let (esa, msb, location) =
                        crate::orchestrator::market_reference::quotation_parties_location(msg)
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "35003 requires NAD+MS/MR and a single NAD+DP LOC+172".into(),
                                )
                            })?;
                    let lokations_id = location.to_owned();
                    let document_number = super::document_number(msg)
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "35003 requires its BGM document number".into(),
                            )
                        })?
                        .to_owned();
                    let product = requested_product(msg)?;
                    let messprodukt = product.code.to_owned();
                    let ebene = product.ebene;
                    // REQOTE AHB 1.2, Kap. 4.3, p. 11.
                    let wunschtermin = extract_dtm_date(msg, "76").ok_or_else(|| {
                        EngineError::Deserialization(
                            "35003 requires a valid DTM+76 Leistungsbeginn".into(),
                        )
                    })?;
                    let smgw = smgw_target(r.segments(), &messprodukt);
                    let gegenstand = Box::new(mako_wim::esa::Bestellgegenstand {
                        messprodukt,
                        wunschtermin,
                        zeitraum_bis: None,
                        // The REQOTE carries no `IMD`; the Abo mode is stated
                        // on the ORDERS that follows.
                        abonnement: mako_wim::esa::Abonnement::StartAbo,
                        smgw,
                    });
                    Ok(WertebestellungCommand::ReceiveAnfrage {
                        pid,
                        esa: MarktpartnerCode::new(esa),
                        msb: MarktpartnerCode::new(msb),
                        document_number,
                        content_digest: super::message_content_digest(
                            r.assoc_code(),
                            r.segments(),
                        )?,
                        ebene,
                        lokations_id,
                        gegenstand,
                        message_ref,
                        quittung,
                        // Filled by the makod ingest consent gate before spawn.
                        consent_block: None,
                    })
                }
                BESTELLUNG_PID => Ok(WertebestellungCommand::ReceiveBestellung {
                    document_number: super::document_number(msg)
                        .ok_or_else(|| {
                            EngineError::Deserialization("ESA order requires BGM DE 1004".into())
                        })?
                        .to_owned(),
                    pid,
                    message_ref,
                    // `IMD+7081` is Muss on 17007; `Z01` (Abo) is the reading
                    // that keeps a running subscription terminable, and the
                    // AHB profile validator rejects a message without it.
                    abonnement: extract_abonnement(msg)
                        .unwrap_or(mako_wim::esa::Abonnement::StartAbo),
                    quittung,
                    // Filled by the makod ingest consent gate before spawn.
                    consent_block: None,
                }),
                ABBESTELLUNG_PID => {
                    // UC 4.3 Nr. 1: the ESA ends a running delivery. The stop
                    // date is `DTM+203` Ausführungsdatum — **Muss** on 17008
                    // (ORDERS AHB 1.1b Kap. 4.15); `Z11` is not a qualifier this
                    // message uses.
                    let day = extract_dtm_date(msg, "203").ok_or_else(|| {
                        EngineError::Deserialization(
                            "17008 requires a valid DTM+203 Ausführungsdatum".into(),
                        )
                    })?;
                    let beendigung_zum =
                        mako_fristen::tagesbeginn_utc(day, mako_fristen::Sparte::Strom);
                    Ok(WertebestellungCommand::ReceiveAbbestellung {
                        document_number: super::document_number(msg)
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "ESA order requires BGM DE 1004".into(),
                                )
                            })?
                            .to_owned(),
                        pid,
                        message_ref,
                        beendigung_zum,
                        quittung,
                    })
                }
                STORNIERUNG_PID => Ok(WertebestellungCommand::ReceiveStornierung {
                    document_number: super::document_number(msg)
                        .ok_or_else(|| {
                            EngineError::Deserialization("ESA order requires BGM DE 1004".into())
                        })?
                        .to_owned(),
                    pid,
                    message_ref,
                    quittung,
                }),
                other => Err(EngineError::Deserialization(format!(
                    "WiM Wertebestellung adapter: PID {other} is not an ESA inbound PID \
                     (expected 35003, 17007, 17008 or 39002)"
                ))),
            }
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`EsaWertebestellungWorkflow`].
///
/// The ESA-origination side: it *receives* the MSB's answers and resumes the
/// process it started. Maps the inbound MSB→ESA responses to `Receive*`:
///
/// | PID | Message | Command |
/// |---|---|---|
/// | 15003 | QUOTES | `ReceiveAngebot` (UC 4.1 Nr. 2) |
/// | 19011 | ORDRSP | `ReceiveBestaetigung` (Ab-/Bestellung) |
/// | 19012 | ORDRSP | `ReceiveAblehnung` (Ab-/Bestellung) |
/// | 19013 | ORDRSP | `ReceiveStornierungAntwort` (Bestätigung) |
/// | 19014 | ORDRSP | `ReceiveStornierungAntwort` (Ablehnung) |
#[must_use]
pub fn esa_wertebestellung_registry() -> AdapterRegistry<EsaWertebestellungWorkflow> {
    use mako_wim::esa_wertebestellung::{
        ABLEHNUNG_PID, ANGEBOT_PID, BEENDIGUNG_MSB_PID, BESTAETIGUNG_PID,
        EsaWertebestellungCommand, STORNO_ABLEHNUNG_PID, STORNO_BESTAETIGUNG_PID,
    };
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for ESA Wertebestellung adapter".into(),
                )
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "ESA Wertebestellung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());

            match pid {
                ANGEBOT_PID => {
                    let (msb, esa, location) =
                        crate::orchestrator::market_reference::quotation_parties_location(msg)
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "15003 requires NAD+MS/MR and a single NAD+DP LOC+172".into(),
                                )
                            })?;
                    let document =
                        crate::orchestrator::market_reference::header_order_reference(msg, "AAV")
                            .ok_or_else(|| {
                            EngineError::Deserialization(
                                "15003 requires a single SG1 RFF+AAV".into(),
                            )
                        })?;
                    let request = mako_wim::esa_wertebestellung::QuotedRequest {
                        esa: MarktpartnerCode::new(esa),
                        msb: MarktpartnerCode::new(msb),
                        location: location.to_owned(),
                        document: document.to_owned(),
                    };
                    let AnyMessage::Quotes(q) = msg else {
                        return Err(EngineError::Deserialization("15003 requires QUOTES".into()));
                    };
                    let content_digest =
                        super::message_content_digest(q.assoc_code(), q.segments())?;
                    let document_number = super::document_number(msg)
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "15003 requires its BGM document number".into(),
                            )
                        })?
                        .to_owned();
                    let product = requested_product(msg)?;
                    let angebot = extract_angebot(msg).filter(|a| a.prices_product(product.code))
                        .ok_or_else(|| EngineError::Deserialization("15003 requires the article prices and registers of the requested product".into()))?;
                    // `DTM+273` is a **duration**, not a date: QUOTES AHB 1.1a
                    // Kap. 4.3 gives DE 2380 as „Zeitraum" with condition [908]
                    // („Mögliche Werte: 1 bis n") and DE 2379 as `802` Monat /
                    // `803` Woche / `804` Tag. Read as `CCYYMMDD` it finds
                    // nothing in a conformant message.
                    let bindungsfrist = extract_dauer(msg, "273").ok_or_else(|| {
                        EngineError::Deserialization(
                            "15003 requires a dated DTM+137 and positive DTM+273 offer validity"
                                .into(),
                        )
                    })?;
                    let start = msg
                        .segments()
                        .iter()
                        .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("469"))
                        .and_then(|s| {
                            super::parse_dtm_datetime(s.component_str(0, 1)?, s.component_str(0, 2))
                        })
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "15003 requires DTM+469 earliest delivery".into(),
                            )
                        })?;
                    Ok(EsaWertebestellungCommand::ReceiveAngebot {
                        messprodukt: product.code.to_owned(),
                        content_digest,
                        request,
                        document_number,
                        message_ref,
                        bindungsfrist,
                        // `DTM+469` — the earliest start the MSB offers, Muss.
                        fruehester_start: Some(start),
                        angebot: Box::new(angebot),
                    })
                }
                mako_wim::wertebestellung::ANFRAGE_ABLEHNUNG_PID => {
                    let AnyMessage::Iftsta(i) = msg else {
                        return Err(EngineError::Deserialization("21033 requires IFTSTA".into()));
                    };
                    let report = i
                        .quotation_refusal()
                        .filter(|r| {
                            r.tree == mako_pruefung::codes::EBD_ESA_ANFRAGE
                                && r.earliest.is_none()
                                && r.text.is_none()
                        })
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "21033 requires an addressed E_0252 status".into(),
                            )
                        })?;
                    let location = report.location.ok_or_else(|| {
                        EngineError::Deserialization("E_0252 requires SG14 LOC+172".into())
                    })?;
                    Ok(EsaWertebestellungCommand::ReceiveAnfrageAblehnung {
                        request: mako_wim::esa_wertebestellung::QuotedRequest {
                            esa: MarktpartnerCode::new(report.receiver),
                            msb: MarktpartnerCode::new(report.sender),
                            document: report.request.to_owned(),
                            location: location.to_owned(),
                        },
                        document_number: report.document.to_owned(),
                        content_digest: super::message_content_digest(
                            i.assoc_code(),
                            i.segments(),
                        )?,
                        message_ref,
                        antwort_code: report.code.to_owned(),
                    })
                }
                BESTAETIGUNG_PID => Ok(EsaWertebestellungCommand::ReceiveBestaetigung {
                    abonnement: order_mode(msg).ok_or_else(|| {
                        EngineError::Deserialization("ORDRSP requires the original order mode".into())
                    })?,
                    original_document: crate::orchestrator::market_reference::header_order_reference(msg, "ON").ok_or_else(|| EngineError::Deserialization("ESA reply requires the original document in SG1 RFF+ON".into()))?.to_owned(),
                    message_ref,
                    antwort: extract_antwort(msg),
                    smgw_quelle: extract_smgw_quelle(msg),
                }),
                ABLEHNUNG_PID => Ok(EsaWertebestellungCommand::ReceiveAblehnung {
                    abonnement: order_mode(msg).ok_or_else(|| {
                        EngineError::Deserialization("ORDRSP requires the original order mode".into())
                    })?,
                    original_document: crate::orchestrator::market_reference::header_order_reference(msg, "ON").ok_or_else(|| EngineError::Deserialization("ESA reply requires the original document in SG1 RFF+ON".into()))?.to_owned(),
                    message_ref,
                    antwort: extract_antwort(msg),
                }),
                STORNO_BESTAETIGUNG_PID | STORNO_ABLEHNUNG_PID => {
                    Ok(EsaWertebestellungCommand::ReceiveStornierungAntwort {
                    original_document: crate::orchestrator::market_reference::header_order_reference(msg, "ACW").ok_or_else(|| EngineError::Deserialization("ESA reply requires the original document in SG1 RFF+ACW".into()))?.to_owned(),
                        pid,
                        message_ref,
                        antwort: extract_antwort(msg),
                    })
                }
                BEENDIGUNG_MSB_PID => {
                    // IFTSTA 21042 (WiM Umsetzungsstatus, MSB → ESA, UC 4.4).
                    //
                    // The Beendigung date is `SG15 DTM+93` „Datum
                    // Vertragsende" (IFTSTA AHB 2.1 Kap. 6.9) — **not** the first
                    // DTM in the message, which is `DTM+137`, the day the MSB
                    // wrote the notice.
                    let beendigung_zum = extract_dtm_date(msg, "93")
                        .map(|day| mako_fristen::tagesbeginn_utc(day, mako_fristen::Sparte::Strom))
                        .ok_or_else(|| EngineError::Deserialization("ESA termination requires SG15 DTM+93".into()))?;
                    Ok(EsaWertebestellungCommand::ReceiveBeendigungDurchMsb {
                        message_ref,
                        beendigung_zum,
                        reason: esa_freitext(msg, "ACB"),
                    })
                }
                other => Err(EngineError::Deserialization(format!(
                    "ESA Wertebestellung adapter: PID {other} is not an ESA inbound response \
                     (expected 15003, 19011, 19012, 19013, 19014, 21033 or 21042)"
                ))),
            }
        },
    ));
    registry
}

// ── WiM Preisliste PRICAT (PIDs 27001–27003) ──────────────────────────────────

/// Build an [`AdapterRegistry`] for [`WimPreislisteWorkflow`].
///
/// Handles inbound PRICAT price-list messages from MSB to nMSB.
/// Produces [`PreislisteCommand::ReceivePricat`].
#[must_use]
pub fn wim_preisliste_registry() -> AdapterRegistry<WimPreislisteWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Preisliste adapter".into(),
                )
            })?;
            let AnyMessage::Pricat(p) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Preisliste adapter: expected PRICAT message (PIDs 27001–27003)".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Preisliste adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            Ok(PreislisteCommand::ReceivePricat {
                pid,
                sender: MarktpartnerCode::new(
                    p.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    p.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── WiM INSRPT (PIDs 23001/23003/23004/23005/23008/23009/23011/23012) ────────

/// Build an [`AdapterRegistry`] for [`WimInsrptWorkflow`], **in both Sparten**.
///
/// Handles every inbound INSRPT of the Störungsbehebung in der Messlokation,
/// on both sides of it: 23001 opens the process at the **MSB**, the rest are
/// the MSB's answers arriving at the **Störungsmelder**.
///
/// The INSRPT AHB is Sparte-neutral, so `sparte` comes from the recipient
/// MP-ID. The inbound meter classification sizes the first response window.
/// A Strom confirmation supplies the meter registry class for the result window.
#[must_use]
pub fn wim_insrpt_registry(
    received_at: time::OffsetDateTime,
    sparte: Sparte,
    messtechnik: mako_fristen::antwort::Messtechnik,
) -> AdapterRegistry<WimInsrptWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Strom INSRPT adapter".into(),
                )
            })?;
            let AnyMessage::Insrpt(insrpt) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Strom INSRPT adapter: expected INSRPT message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Strom INSRPT adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let tx = insrpt.transaction(pid.as_u32()).ok_or_else(|| {
                EngineError::Deserialization(
                    "inspection report requires one addressed SG3 DOC and its SG4 references"
                        .into(),
                )
            })?;
            let sender = MarktpartnerCode::new(tx.sender);
            let message_ref = MessageRef::new(tx.transaction);
            match pid.as_u32() {
                // 23001 arrives at the MSB and opens the process there. The
                // Melder side never ingests it — it sent it.
                23_001 => Ok(StoerungsmeldungCommand::ReceiveStoerungsmeldung {
                    pid,
                    melder_mp_id: sender,
                    msb_mp_id: MarktpartnerCode::new(tx.receiver),
                    melo_id: MeLo::new(tx.location),
                    sparte,
                    document_date: insrpt
                        .dtm()
                        .iter()
                        .find(|d| d.qualifier == "137")
                        .and_then(|d| d.value.clone())
                        .unwrap_or_default(),
                    message_ref,
                    received_at,
                    messtechnik,
                }),
                23_005 | 23_009 | 23_011 | 23_012 => {
                    Ok(StoerungsmeldungCommand::ReceiveInformationsmeldung {
                        pid,
                        sender,
                        message_ref,
                    })
                }
                _ => Ok(StoerungsmeldungCommand::ReceiveAntwort {
                    pid,
                    sender,
                    message_ref,
                }),
            }
        },
    ));
    registry
}

// ── WiM Technikänderung ORDERS 17011 / ORDRSP 19005/19006 ────────────────────

/// Build an [`AdapterRegistry`] for [`WimTechnikAenderungWorkflow`].
///
/// Both sides of the Technikänderung: an inbound **ORDERS 17011** (NB, LF an
/// MSB — ORDERS AHB 1.1b Kap. 4.12) is the MSB's copy of an Auftrag and becomes
/// `TechnikAenderungCommand::ReceiveAuftrag`; an inbound **ORDRSP** answers an
/// Auftrag mako sent and resumes that process, never spawns one.
///
/// The accepted/rejected split is carried by the ORDRSP **PID** rather than the
/// BGM response code: 19005 (Auftragsbestätigung) confirms, 19006 rejects.
/// `TechnikAenderungCommand::ReceiveOrdrsp` re-derives that split from the PID,
/// so the adapter only supplies the human-readable rejection reason.
///
/// # Segment mapping (BDEW ORDRSP AHB — WiM Strom Teil 1)
///
/// | Segment | Field | Description |
/// |---|---|---|
/// | `BGM` element 2 comp. 0 | response code | `27` = accepted; anything else is quoted into `reason` |
/// | `FTX` element 3 comp. 0 | free text | Preferred rejection reason when present |
/// | `BGM` element 0 comp. 0 | `message_ref` | Falls back to the interchange message reference |
#[must_use]
pub fn wim_technik_aenderung_registry() -> AdapterRegistry<WimTechnikAenderungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Technikänderung adapter".into(),
                )
            })?;

            if let AnyMessage::Orders(o) = msg {
                let orders_pid = msg
                    .detect_pruefidentifikator()
                    .map_err(|e| {
                        EngineError::Deserialization(format!(
                            "WiM Technikänderung adapter: PID detection failed: {e}"
                        ))
                    })
                    .and_then(convert_pid)?;
                let (validation_passed, validation_errors) = super::ahb_verdict(msg);
                let location_id = o
                    .segments()
                    .iter()
                    .find(|s| s.tag == "LOC")
                    .and_then(|s| s.component_str(1, 0))
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned);
                let kopf = super::msb_eingang::orders_kopf(o);
                let beauftragung = o
                    .segments()
                    .iter()
                    .find(|s| s.tag == "BGM")
                    .and_then(|s| s.component_str(0, 0))
                    .unwrap_or("")
                    .to_owned();
                let boundary = |qualifier| {
                    let mut markers = o
                        .segments()
                        .iter()
                        .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier));
                    let dtm = markers.next()?;
                    if markers.next().is_some() || dtm.component_str(0, 2) != Some("303") {
                        return None;
                    }
                    let at = super::parse_dtm_datetime(dtm.component_str(0, 1)?, Some("303"))?;
                    mako_fristen::tag_des_beginns(at, mako_fristen::Sparte::Strom).ok()
                };
                use mako_wim::technik_aenderung::{
                    BGM_BESTELLUNG_NACH_ANGEBOT, BGM_DIREKTE_BEAUFTRAGUNG, ExecutionPeriod,
                };
                let requested_period = match beauftragung.as_str() {
                    BGM_DIREKTE_BEAUFTRAGUNG => boundary("203").map(|day| ExecutionPeriod {
                        first_day: day,
                        last_day: day,
                    }),
                    // The last day inside the interval precedes its ending midnight (Allgemeine Festlegungen 6.1d, Kap. 3.1, pp. 28–31).
                    BGM_BESTELLUNG_NACH_ANGEBOT => boundary("469")
                        .zip(boundary("472").and_then(time::Date::previous_day))
                        .filter(|(first, last)| first <= last)
                        .map(|(first_day, last_day)| ExecutionPeriod {
                            first_day,
                            last_day,
                        }),
                    _ => None,
                };
                let produkte = o
                    .segments()
                    .iter()
                    .filter(|s| {
                        s.tag == "PIA"
                            && s.component_str(0, 0) == Some("5")
                            && s.component_str(1, 1) == Some("Z11")
                    })
                    .filter_map(|s| s.component_str(1, 0))
                    .map(str::to_owned)
                    .collect();
                return Ok(TechnikAenderungCommand::ReceiveAuftrag {
                    orders_pid,
                    sender: mako_engine::types::MarktpartnerCode::new(kopf.sender),
                    location_id,
                    message_ref: MessageRef::new(msg.message_ref()),
                    kopf: mako_wim::technik_aenderung::AuftragKopf {
                        empfaenger: kopf.empfaenger,
                        dokumentennummer: kopf.dokumentennummer,
                        beauftragung,
                        requested_period,
                        produkte,
                    },
                    validation_passed,
                    validation_errors,
                });
            }
            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Technikänderung adapter: expected ORDERS or ORDRSP message".into(),
                ));
            };

            let ordrsp_pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Technikänderung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            // A rejection reason is only meaningful for the negative PIDs; the
            // workflow discards it for 19003/19005. Prefer the FTX free text and
            // fall back to quoting the BGM response code.
            let reason = o
                .segments()
                .iter()
                .find(|s| s.tag == "FTX")
                .and_then(|s| s.component_str(3, 0))
                .map(str::to_owned)
                .or_else(|| {
                    o.segments()
                        .iter()
                        .find(|s| s.tag == "BGM")
                        .and_then(|s| s.component_str(2, 0))
                        .map(|code| format!("ORDRSP response code: {code}"))
                });

            // `SG2 AJT` — DE 4465 the code, DE 1082 the tree it names
            // (ORDRSP AHB 1.1b Kap. 4.12, S. 52–53).
            let ajt = o.segments().iter().find(|s| s.tag == "AJT");
            let antwort = ajt
                .and_then(|s| s.component_str(0, 0))
                .filter(|c| !c.is_empty())
                .map(|code| {
                    mako_engine::envelope::Antwortcode::new(
                        code,
                        ajt.and_then(|s| s.component_str(1, 0))
                            .filter(|l| !l.is_empty()),
                    )
                });

            Ok(TechnikAenderungCommand::ReceiveOrdrsp {
                ordrsp_pid,
                reason,
                message_ref: MessageRef::new(msg.message_ref()),
                antwort,
            })
        },
    ));
    registry
}

// ── WiM Weiterverpflichtung (ORDERS 17002 → ORDRSP 19003/19004) ─────────────

/// The canonical MSB licence covers both the electricity and gas meter operators.
pub(crate) fn continuation_responder(
    parties: &crate::party_registry::MpIdRegistry,
    role: &str,
    receiver: &str,
) -> bool {
    match role {
        "MSB" => ["MSB", "GMSB"]
            .into_iter()
            .any(|r| parties.mp_id_for_role(r) == Some(receiver)),
        "AMSB" => parties.mp_id_for_role("AMSB") == Some(receiver),
        _ => false,
    }
}

/// Build an [`AdapterRegistry`] for [`mako_wim::WimWeiterverpflichtungWorkflow`].
///
/// Only the inbound leg: ORDERS 17002, the NB ordering this MSB to keep
/// operating a Messlokation whose Abmeldung has no successor yet (WiM Teil 1
/// Kap. 2.4.2 Nr. 5). The ORDRSP answer is an outbox entry the workflow
/// renders, so it needs no adapter.
///
/// The „verschobenes Zuordnungsende" comes from the ORDERS `DTM` — it is the
/// date the whole decision turns on, because the Weiterverpflichtungszeitraum
/// is capped at three months or one from the confirmed Zuordnungsende.
#[must_use]
pub fn wim_weiterverpflichtung_registry(
    sparte: mako_engine::types::Sparte,
) -> AdapterRegistry<WimWeiterverpflichtungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Weiterverpflichtung adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Weiterverpflichtung adapter: expected ORDERS message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Weiterverpflichtung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            let (nb, msba) = super::message_parties(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "17002 requires one sending NB and one receiving MSB".into(),
                )
            })?;
            let document = super::document_number(msg).ok_or_else(|| {
                EngineError::Deserialization("17002 requires one BGM document number".into())
            })?;
            // ORDERS AHB 1.1b ch. 4.11 p. 82: LOC+172 belongs to the delivery address NAD+DP.
            let header = o
                .segments()
                .split(|s| matches!(s.tag.as_ref(), "LIN" | "UNS"))
                .next()
                .unwrap_or_default();
            let mut delivery = header
                .chunk_by(|_, next| next.tag != "NAD")
                .filter(|group| group[0].tag == "NAD" && group[0].element_str(0) == Some("DP"));
            let melo = delivery
                .next()
                .and_then(|group| {
                    let mut locations = group.iter().filter(|s| s.tag == "LOC");
                    let loc = locations.next()?;
                    (locations.next().is_none() && loc.component_str(0, 0) == Some("172"))
                        .then(|| loc.component_str(1, 0))
                        .flatten()
                })
                .filter(|id| !id.is_empty() && delivery.next().is_none())
                .ok_or_else(|| {
                    EngineError::Deserialization(
                        "17002 requires one NAD+DP with one LOC+172 Messlokation".into(),
                    )
                })?;
            Ok(WeiterverpflichtungCommand::ReceiveAuftrag {
                pid,
                sparte,
                nb: MarktpartnerCode::new(nb),
                msba: MarktpartnerCode::new(msba),
                melo_id: MeLo::new(melo),
                dokumentennummer: document.to_owned(),
                content_digest: super::msb_eingang::order_content_digest(o)?,
                // `DTM+Z02` „Verschobener Abmeldetermin" — the date the NB
                // wants the Messstellenbetrieb continued to, the German day it
                // begins in the Sparte (`[UB3]`). The first `DTM` is the
                // Dokumentendatum `137`, not this one.
                verschobenes_zuordnungsende: super::prozesstag(
                    o.dtm().iter().find(|d| d.qualifier == "Z02"),
                    match sparte {
                        mako_engine::types::Sparte::Strom => mako_fristen::Sparte::Strom,
                        mako_engine::types::Sparte::Gas => mako_fristen::Sparte::Gas,
                    },
                )?
                .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── WiM Rechnungsabwicklung MSB über LF (ORDERS 17005/17006, ORDRSP 19009/19010) ──

/// Build an [`AdapterRegistry`] for
/// [`mako_wim::WimRechnungsabwicklungWorkflow`].
///
/// One registry, two message types, because the process has two entries:
///
/// - **ORDERS** 17005 (Bestellung — the LF accepting the quote; terminal on
///   receipt, nothing answers it) or 17006 (Beendigung — either side may send
///   it) → [`RechnungsabwicklungCommand::ReceiveOrders`], spawning a process.
/// - **ORDRSP** 19009/19010 (Bestätigung/Ablehnung der Beendigung) →
///   [`RechnungsabwicklungCommand::ReceiveAntwort`], resuming the process the
///   outbound 17006 opened.
///
/// Directions verified against the BDEW PID overview 4.0 and AWH
/// Aktivitätsdiagramme WiM V1.3 Kap. 2.8–2.11 (EBDs `E_0206`/`E_0209`).
///
/// [`RechnungsabwicklungCommand::ReceiveOrders`]: mako_wim::RechnungsabwicklungCommand::ReceiveOrders
/// [`RechnungsabwicklungCommand::ReceiveAntwort`]: mako_wim::RechnungsabwicklungCommand::ReceiveAntwort
#[must_use]
pub fn wim_rechnungsabwicklung_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<mako_wim::WimRechnungsabwicklungWorkflow> {
    use mako_wim::RechnungsabwicklungCommand;
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Rechnungsabwicklung adapter".into(),
                )
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Rechnungsabwicklung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            match msg {
                AnyMessage::Orders(o) => {
                    let (validation_passed, validation_errors) = super::ahb_verdict(msg);
                    Ok(RechnungsabwicklungCommand::ReceiveOrders {
                        received_on: mako_fristen::berlin_date(received_at),
                        pid,
                        sender: MarktpartnerCode::new(
                            o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                        ),
                        receiver: MarktpartnerCode::new(
                            o.receiver()
                                .and_then(|n| n.party_id.as_deref())
                                .unwrap_or(""),
                        ),
                        message_ref: MessageRef::new(msg.message_ref()),
                        // `BGM` DE 1004 and `DTM+203` — what the 19009/19010
                        // name in `SG1 RFF+ON` and restate (ORDRSP AHB 1.1b
                        // Kap. 4.14, S. 57–58). Strom only (`[61]`).
                        dokumentennummer: o
                            .bgm()
                            .and_then(|b| b.document_id.as_deref())
                            .unwrap_or("")
                            .to_owned(),
                        ausfuehrungsdatum: super::prozesstag(
                            o.dtm().iter().find(|d| d.qualifier == "203"),
                            mako_fristen::Sparte::Strom,
                        )?,
                        validation_passed,
                        validation_errors,
                    })
                }
                AnyMessage::Ordrsp(o) => {
                    // `SG2 AJT` — DE 4465 the code, DE 1082 its list.
                    let ajt = o.segments().iter().find(|s| s.tag == "AJT");
                    let antwort = ajt
                        .and_then(|s| s.component_str(0, 0))
                        .filter(|c| !c.is_empty())
                        .map(|code| {
                            mako_engine::envelope::Antwortcode::new(
                                code,
                                ajt.and_then(|s| s.component_str(1, 0))
                                    .filter(|l| !l.is_empty()),
                            )
                        });
                    Ok(RechnungsabwicklungCommand::ReceiveAntwort {
                        pid,
                        message_ref: MessageRef::new(msg.message_ref()),
                        antwort,
                    })
                }
                AnyMessage::Iftsta(i) => {
                    let report = i.billing_offer_refusal().ok_or_else(|| {
                        EngineError::Deserialization(
                            "billing offer refusal requires its addressed offer and status".into(),
                        )
                    })?;
                    use mako_wim::rechnungsabwicklung::AngebotHerkunft;
                    let origin = match report.tree {
                        mako_pruefung::codes::EBD_RECHNUNGSABWICKLUNG_ANGEBOT => {
                            AngebotHerkunft::AngebotDurchMsb
                        }
                        mako_pruefung::codes::EBD_RECHNUNGSABWICKLUNG_ANFRAGE_ANTWORT => {
                            AngebotHerkunft::AnfrageDurchLf
                        }
                        _ => {
                            return Err(EngineError::Deserialization(
                                "invalid billing offer refusal tree".into(),
                            ));
                        }
                    };
                    Ok(RechnungsabwicklungCommand::ReceiveAngebotAblehnung {
                        sender: MarktpartnerCode::new(report.sender),
                        receiver: MarktpartnerCode::new(report.receiver),
                        herkunft: Some(origin),
                        antwort_code: Some(report.code.to_owned()),
                        message_ref: MessageRef::new(msg.message_ref()),
                    })
                }
                _ => Err(EngineError::Deserialization(
                    "WiM Rechnungsabwicklung adapter: expected ORDERS, ORDRSP or IFTSTA".into(),
                )),
            }
        },
    ));
    registry
}
