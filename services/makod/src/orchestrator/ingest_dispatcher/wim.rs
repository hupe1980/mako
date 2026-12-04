//! WiM Strom ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery, extraction helpers, and the consent gate live in `super`.

use super::*;
use mako_service::market_reference::Direction;

impl EdifactIngestDispatcher {
    /// Phase-2 dispatch arms for the WiM Strom workflow family:
    /// `wim-device-change`
    /// `wim-geraeteubernahme`
    /// `wim-invoic`
    /// `wim-insrpt`
    /// `wim-preisanfrage`
    /// `wim-preisliste`
    /// `wim-technik-aenderung`
    pub(super) async fn dispatch_wim(
        &self,
        msg: &AnyMessage,
        workflow_name: &str,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        let received_at = inbound.received_at;
        let fv = detect_format_version(msg);
        let raw = msg;

        match workflow_name {
            // ── WiM Messstellenbetrieb — EDIFACT/AS4 channel ──────────────
            // PIDs 55042/55039: nMSB initiates (Anmeldung/Kündigung → NB) — spawn.
            // PIDs 55051/55168: NB initiates (Ende/Verpflichtungsanfrage → MSB) — spawn.
            //
            // NOTE: the REST API-Webdienste channel (WimOrderHandler in webdienste.rs)
            // is the primary transport for API-capable counterparties.  This arm
            // covers the AS4/EDIFACT path for counterparties that only support AS4.
            // MeLo ID is extracted from the first UTILMD transaction IDE segment
            // (object_id component) — the same field the wim_registry adapter uses.
            "wim-device-change" => match pid {
                55168 | 44168 if matches!(msg, AnyMessage::Utilmd(u) if u.bgm().is_some_and(|b|b.document_code=="Z40")) =>
                {
                    use mako_wim::commissioning::{CommissioningCommand, WimCommissioningWorkflow};
                    if self.rolle_des_empfaengers(msg) != Some("MSB")
                        || Some(self.sparte_of(msg)) != mako_wim::geraetewechsel::wim_sparte(pid)
                        || !adapters::ahb_verdict(msg).0
                    {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::commissioning::WORKFLOW_NAME,
                            reason: "invalid_gmsb_instruction",
                        });
                    }
                    let source = adapters::commissioning_instruction(msg)?;
                    let key = source.key();
                    let location = source.melo.as_str().to_owned();
                    self.spawn_or_resume_keyed::<WimCommissioningWorkflow>(
                        inbound,
                        &key,
                        mako_wim::commissioning::WORKFLOW_NAME,
                        CommissioningCommand::Open(source),
                        &fv,
                        &[],
                        &[&location],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                // The MSB-Wechsel Anfragen, in **both Sparten**: 55039/55042/
                // 55051/55168 (WiM Strom Teil 1) and 44039/44042/44051/44168
                // (AWH WiM Gas 2.0). Same Use-Cases, same Fristen, one workflow.
                55_042 | 55_039 | 55_051 | 55_168 | 44_042 | 44_039 | 44_051 | 44_168 => {
                    if matches!(pid, 55168 | 44168) {
                        if self.rolle_des_empfaengers(msg) != Some("MSB")
                            || Some(self.sparte_of(msg))
                                != mako_wim::geraetewechsel::wim_sparte(pid)
                        {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: mako_wim::WORKFLOW_NAME,
                                reason: "unaddressed_gmsb_instruction",
                            });
                        }
                        let source = adapters::commissioning_instruction(msg)?;
                        let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                        return self
                            .spawn_or_resume_keyed::<WimDeviceChangeWorkflow>(
                                inbound,
                                &source.key(),
                                mako_wim::WORKFLOW_NAME,
                                cmd,
                                &fv,
                                &[],
                                &[source.melo.as_str()],
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    let melo_id = extract_melo_from_utilmd(msg);
                    // **No deadlines passed here.** The business answer
                    // depends on the PID and the Sparte — 3 / 5 / 7 / 1
                    // Werktage per Anwendungsfall — and the workflow returns it
                    // with the `ValidationPassed` event so it lands on the same
                    // transaction.
                    self.spawn_or_resume_guarded::<WimDeviceChangeWorkflow>(
                        inbound,
                        &melo_id,
                        "wim-device-change",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                // UTILMD 44183 „Ende MSB von NB" — the Gas NB informing the MSB
                // of a Stilllegung. It asks nothing and is recorded against the
                // Messlokation's open process, or skipped when there is none.
                mako_wim::geraetewechsel::ENDE_MSB_VOM_NB_PID => {
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    let melo_id = extract_melo_from_utilmd(msg);
                    self.resume_by_key::<WimDeviceChangeWorkflow>(
                        inbound,
                        &melo_id,
                        "wim-device-change",
                        cmd,
                    )
                    .await
                }
                // Antwort PIDs close an order **we** sent — resume, never spawn.
                // An answer with no open order is Skipped rather than creating
                // an orphan stream.
                reply if mako_wim::antwort_pid_meaning(reply).is_some() => {
                    let workflow_name = mako_wim::WORKFLOW_NAME;
                    let AnyMessage::Utilmd(u) = msg else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "expected_utilmd",
                        });
                    };
                    let [transaction] = u.transactions() else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "expected_single_assignment_answer",
                        });
                    };
                    let Some((responder, requester)) = adapters::message_parties(msg) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "missing_or_ambiguous_parties",
                        });
                    };
                    let mut references = transaction.references.iter().filter(|r| {
                        r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER
                    });
                    let Some(original) = references
                        .next()
                        .and_then(|r| r.reference.as_deref())
                        .filter(|r| !r.is_empty() && references.next().is_none())
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "missing_or_ambiguous_order_reference",
                        });
                    };
                    // UTILMD AHB Strom 2.2 ch. 10.1–10.4 and Gas 1.2 ch. 6.1–6.5.
                    let (request, _) =
                        mako_wim::antwort_pid_meaning(reply).expect("matched WiM reply");
                    let qualifier = if request >= 55_000 { "Z17" } else { "172" };
                    let key = crate::orchestrator::market_reference::msb_order_request(
                        request, requester, responder, original,
                    );
                    let candidates = self
                        .store
                        .as_process_registry()
                        .lookup_correlated(self.tenant_id, &key)
                        .await?;
                    let identity = match response_identity(candidates, workflow_name) {
                        Ok(id) => id,
                        Err(outcome) => return Ok(outcome),
                    };
                    let process = Process::<WimDeviceChangeWorkflow, _>::from_identity(
                        Arc::clone(&self.store),
                        identity.clone(),
                    );
                    let state = process.state().await?;
                    let mako_wim::DeviceChangeState::AuftragGesendet(order) = state.offen() else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "order_already_answered",
                        });
                    };
                    if !transaction.locations.iter().any(|loc| {
                        loc.qualifier == qualifier
                            && loc.location_id.as_deref() == Some(order.melo_id.as_str())
                    }) {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "assignment_location_mismatch",
                        });
                    }
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_identity::<WimDeviceChangeWorkflow>(
                        inbound,
                        workflow_name,
                        identity,
                        cmd,
                    )
                    .await
                }
                p if mako_wim::geraetewechsel::GESAMTVORGANG_PIDS.contains(&p) => {
                    let workflow_name = "wim-device-change";
                    let AnyMessage::Iftsta(status) = msg else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "expected_iftsta",
                        });
                    };
                    let Some((sender, receiver)) = adapters::iftsta_parties(status) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "missing_or_ambiguous_parties",
                        });
                    };
                    let Some(location) = adapters::single_iftsta_location(status) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "missing_or_ambiguous_location",
                        });
                    };
                    if matches!(p, 21009 | 21010) && adapters::iftsta_referenz(status).is_none() {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "missing_or_ambiguous_report_reference",
                        });
                    }
                    let answer_to = adapters::iftsta_answer_ref(status);
                    let mut matches = Vec::new();
                    for id in self
                        .store
                        .as_process_registry()
                        .lookup_correlated(self.tenant_id, location)
                        .await?
                    {
                        if id.workflow_id.name.as_ref() != workflow_name {
                            continue;
                        }
                        let process = Process::<WimDeviceChangeWorkflow, _>::from_identity(
                            Arc::clone(&self.store),
                            id.clone(),
                        );
                        if process.state().await?.expects_gesamtvorgang(
                            p,
                            sender,
                            receiver,
                            location,
                            answer_to.as_ref(),
                        ) {
                            matches.push(id);
                        }
                    }
                    let identity = match response_identity(matches, workflow_name) {
                        Ok(id) => id,
                        Err(outcome) => return Ok(outcome),
                    };
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_identity::<WimDeviceChangeWorkflow>(
                        inbound,
                        workflow_name,
                        identity,
                        cmd,
                    )
                    .await
                }
                // IFTSTA status/Vollzugsmeldung (21007, 21009–21018, 21029–21032) —
                // informational device-change status; resume by the MeLo carried in
                // the IFTSTA's single LOC (per the AHB profile). Never spawns.
                p if mako_wim::geraetewechsel::IFTSTA_PIDS.contains(&p) => {
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    let melo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<WimDeviceChangeWorkflow>(
                        inbound,
                        melo_id.as_str(),
                        "wim-device-change",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "wim-device-change",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // The MSBA receives ORDERS 17001/17009. Its replies reach the MSBN workflow below.
            "wim-geraeteubernahme" => match pid {
                17001 | 17009 => {
                    let cmd =
                        adapters::wim_geraeteubernahme_registry(received_at, self.sparte_of(msg))
                            .dispatch(raw, &fv)?;
                    let mako_wim::GeraeteubernahmeCommand::ReceiveOrders {
                        pid,
                        sender,
                        receiver,
                        orders_nummer,
                        ..
                    } = &cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected the MSBN's ORDERS".into(),
                        ));
                    };
                    let original = crate::orchestrator::market_reference::order(
                        Direction::Inbound,
                        (sender.as_str(), "MSB"),
                        (receiver.as_str(), "MSB"),
                        orders_nummer,
                        pid.as_u32(),
                    );
                    let key = if original.is_valid() {
                        original.key("")
                    } else {
                        String::new()
                    };
                    self.spawn_or_resume_guarded::<WimGeraeteubernahmeWorkflow>(
                        inbound,
                        &key,
                        "wim-geraeteubernahme",
                        cmd,
                        &fv,
                        &[],
                        // The crate publishes the verdict; a local `!is_terminal()`
                        // would be a second definition of the same domain fact,
                        // and it differs — `New` occupies nothing.
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "wim-geraeteubernahme",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ORDRSP AHB 1.1b chapters 4.9.2 and 4.10, pp. 43–48: SG1 RFF+ON identifies
            // the sent document, and SG3 NAD+MS/MR reverse its parties.
            "wim-geraeteubernahme-msbn" => {
                if mako_wim::geraeteubernahme_msbn::ANTWORT_PIDS.contains(&pid) {
                    let cmd = adapters::wim_geraeteubernahme_msbn_registry().dispatch(raw, &fv)?;
                    let mako_wim::geraeteubernahme_msbn::MsbnCommand::ReceiveAntwort { antwort } =
                        &cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected the MSBA's order answer".into(),
                        ));
                    };
                    let order_ref =
                        crate::orchestrator::market_reference::msbn_order(&antwort.original)
                            .key("");
                    self.resume_by_key::<mako_wim::geraeteubernahme_msbn::WimGeraeteubernahmeMsbnWorkflow>(
                        inbound,
                        &order_ref,
                        "wim-geraeteubernahme-msbn",
                        cmd,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "wim-geraeteubernahme-msbn",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Rechnung (Strom) — PID 31009 ─────────────────────────────
            // PID 31009: MSB-Rechnung (MSB → NB, multi-domain GPKE/WiM) — spawn.
            "wim-invoic" => match pid {
                31009 | 31003 | 31004 => {
                    let mut cmd = adapters::wim_invoic_registry().dispatch(raw, &fv)?;
                    let malo_id = rechnungsempfaenger_key(&extract_invoice_ref_from_invoic(msg));
                    let zahlungsziel = zahlungsziel_due(msg, pid)?;
                    let due_at = if pid == fristen::vorlauf::MSB_RECHNUNG_PID {
                        let tag = fristen::berlin_date(zahlungsziel);
                        use fristen::vorlauf::RechnungEmpfaenger as Payer;
                        let payer = self.rechnung_empfaenger(msg)?;
                        if let mako_invoic::InvoicCommand::ReceiveInvoic {
                            second_answer_due,
                            rechnungstyp,
                            ..
                        } = &mut cmd
                            && matches!(
                                (payer, rechnungstyp.as_deref()),
                                (Payer::Netzbetreiber, Some("MSB")) | (Payer::Esa, Some("KON"))
                            )
                        {
                            *second_answer_due = Some(tag);
                        }
                        let cutoff = fristen::vorlauf::rechnung_antwort_spaetester_uet(
                            pid,
                            payer,
                            tag,
                            HolidayCalendar::BdewMaKo,
                        )
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "invoice deadline outside the supported calendar".into(),
                            )
                        })?;
                        if cutoff < tag {
                            fristen::end_of_day_berlin(cutoff)
                        } else {
                            zahlungsziel
                        }
                    } else {
                        zahlungsziel
                    };
                    self.spawn_or_resume_guarded::<WimInvoicWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-invoic",
                        cmd,
                        &fv,
                        &[(mako_wim::INVOIC_SETTLEMENT_WINDOW_LABEL, due_at)],
                        occupied_by_own_reference,
                    )
                    .await
                }
                // REMADV 33001–33004 (payer → MSB invoicer: payment confirmation
                // or itemized rejection) resume the billing process by the original
                // 31009 invoice number (SG5 DOC DE1004). 33003/33004 are the Strom
                // itemized Abweisungen owned by mako-wim.
                33001..=33004 => {
                    let cmd = adapters::wim_invoic_remadv_registry().dispatch(raw, &fv)?;
                    let invoice_ref = rechnungssteller_key(&extract_invoice_ref_from_remadv(msg));
                    self.resume_by_key::<WimInvoicWorkflow>(
                        inbound,
                        &invoice_ref,
                        "wim-invoic",
                        cmd,
                    )
                    .await
                }
                // COMDIS 29001 (MSB invoicer rejects the payer's REMADV) resumes
                // the same process by the invoice reference.
                29001 => {
                    let cmd = adapters::wim_invoic_comdis_registry().dispatch(raw, &fv)?;
                    let invoice_ref =
                        rechnungsempfaenger_key(&extract_invoice_ref_from_comdis(msg));
                    self.resume_by_key::<WimInvoicWorkflow>(
                        inbound,
                        &invoice_ref,
                        "wim-invoic",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "wim-invoic",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── WiM INSRPT (Strom) — PIDs 23001, 23003, 23004, 23008, 23011/23012 ──
            // PIDs 23001: INSRPT Anfrage Störungsmeldung (gMSB → NB) — spawn.
            // PIDs 23003/23004/23008/23011/23012: INSRPT Antwort — resume.
            "wim-insrpt" => match pid {
                23001 => {
                    // Neither Frist is a function of the PID. Strom states
                    // 3 Werktage for a kME ohne RLM or an mME and 1 for a kME
                    // mit RLM or an iMS (WiM Strom Teil 2 Kap. 1.2 Nr. 2); Gas
                    // states a flat 3, because it has no iMS rollout to branch
                    // on (AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 2). Neither number is
                    // in the message — the MSB's own device registry decides
                    // it. Until that lookup happens at ingest, the **shortest**
                    // window the Sparte can state is registered: an alert that
                    // fires early is visible, one that fires late is not.
                    // `Messtechnik::RlmOderImsMsHs` is that shortest branch in
                    // Strom, and in Gas every branch is the same 3 WT.
                    //
                    // The workflow returns the deadline with the event, so it
                    // is registered on the same transaction as the receipt.
                    let cmd = adapters::wim_insrpt_registry(
                        received_at,
                        self.sparte_of(msg),
                        mako_fristen::antwort::Messtechnik::RlmOderImsMsHs,
                    )
                    .dispatch(raw, &fv)?;
                    let melo_id = extract_melo_from_insrpt(msg);
                    self.spawn_or_resume_guarded::<WimInsrptWorkflow>(
                        inbound,
                        &melo_id,
                        "wim-insrpt",
                        cmd,
                        &fv,
                        &[],
                        |s| !s.is_terminal(),
                    )
                    .await
                }
                // 23005/23009 are the Gas Informationsmeldungen an den NB and
                // 23011/23012 the Strom Weiterleitung an betroffene
                // Marktlokationen. All four accompany an answer rather than
                // being one, so they resume without closing the process.
                23003 | 23004 | 23005 | 23008 | 23009 | 23011 | 23012 => {
                    let cmd = adapters::wim_insrpt_registry(
                        received_at,
                        self.sparte_of(msg),
                        mako_fristen::antwort::Messtechnik::RlmOderImsMsHs,
                    )
                    .dispatch(raw, &fv)?;
                    let melo_id = extract_melo_from_insrpt(msg);
                    self.resume_by_key::<WimInsrptWorkflow>(inbound, &melo_id, "wim-insrpt", cmd)
                        .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "wim-insrpt",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── WiM ESA Wertebestellung (WiM Teil 2 Kap. 4) ───────────────────
            //
            // ORDERS 17007 (Bestellung), 17008 (Abbestellung) and ORDCHG 39002
            // (Stornierung), plus the REQOTE 35003 Anfrage that opens the
            // handshake — 35003 is ESA-specific, so it is registered straight to
            // this workflow rather than being sorted out of the Preisanfrage
            // stream on content.
            name if name == mako_wim::wertebestellung::WORKFLOW_NAME => {
                if pid == mako_wim::wertebestellung::ANFRAGE_PID.as_u32() {
                    let cmd =
                        adapters::wim_wertebestellung_registry(received_at).dispatch(raw, &fv)?;
                    let mako_wim::wertebestellung::WertebestellungCommand::ReceiveAnfrage {
                        document_number,
                        lokations_id,
                        gegenstand,
                        ..
                    } = &cmd
                    else {
                        return Err(mako_engine::error::EngineError::Deserialization(
                            "35003 requires a Werteanfrage".into(),
                        ));
                    };
                    let anfrage_belegnr = document_number.clone();
                    let location = lokations_id.clone();
                    let subscription_key =
                        mako_wim::esa::business_key(&location, &gegenstand.messprodukt);
                    // Consent gate: a revoked consent or an unestablished
                    // framework agreement answers the Werteanfrage with a
                    // QUOTES 15003 Ablehnung instead of an Angebot.
                    let cmd = self.gate_esa_consent(msg, cmd, None).await;
                    // UC 4.1 Nr. 2: "spätester ÜT ist der 5. WT nach dem ÜT von
                    // Nr. 1". The ÜT is the receipt instant the door recorded,
                    // not the dispatch instant.
                    let due_at = fristen::deadline_at_werktage(
                        received_at,
                        mako_wim::wertebestellung::ANGEBOT_FRIST_WT,
                        HolidayCalendar::BdewMaKo,
                    );
                    // Also index under the REQOTE's own Belegnummer: our QUOTES
                    // answer echoes it in `RFF+AAV`, and the ESA's ORDERS then
                    // references our Angebot.
                    self.spawn_or_resume_keyed::<mako_wim::wertebestellung::WimWertebestellungWorkflow>(inbound,
                        subscription_key.as_str(),
                        mako_wim::wertebestellung::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[(mako_wim::wertebestellung::ANGEBOT_WINDOW_LABEL, due_at)],
                        &[anfrage_belegnr.as_str(), location.as_str()],
                        Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
                    )
                    .await
                } else if pid == mako_wim::wertebestellung::STORNIERUNG_PID.as_u32() {
                    // ORDCHG 39002 Stornierung carries no LOC — correlate by
                    // the original Bestellung's Belegnummer echoed in `RFF+ON`
                    // (`ZG-T51`). Resume only; a Stornierung without a running
                    // order is an orphan. Index it under its own Belegnummer
                    // too: our ORDRSP 19013/19014 answer echoes *that* in
                    // `RFF+ACW`, and the ESA keys its process on it.
                    let cmd =
                        adapters::wim_wertebestellung_registry(received_at).dispatch(raw, &fv)?;
                    let key = esa_korrelation_key(msg, pid);
                    let cmd = self.gate_esa_consent(msg, cmd, None).await;
                    let due_at = fristen::deadline_at_werktage(
                        received_at,
                        mako_wim::wertebestellung::ANTWORT_FRIST_WT,
                        HolidayCalendar::BdewMaKo,
                    );
                    let ordchg_belegnr = msg.message_ref();
                    self.resume_by_key_indexing::<mako_wim::wertebestellung::WimWertebestellungWorkflow>(inbound,
                        &key,
                        mako_wim::wertebestellung::WORKFLOW_NAME,
                        cmd,
                        &[(mako_wim::wertebestellung::ANTWORT_WINDOW_LABEL, due_at)],
                        &[ordchg_belegnr],
                    )
                    .await
                } else if pid == mako_wim::wertebestellung::BESTELLUNG_PID.as_u32()
                    || pid == mako_wim::wertebestellung::ABBESTELLUNG_PID.as_u32()
                {
                    let cmd =
                        adapters::wim_wertebestellung_registry(received_at).dispatch(raw, &fv)?;
                    // A conformant ORDERS 17007/17008 carries **no LOC** —
                    // ORDERS AHB 1.1b Kap. 4.15 lists no Meldepunkt segment for
                    // either PID. It correlates by the reference the PID's own
                    // Zuordnungsschlüssel names: `RFF+AAG` (our QUOTES
                    // Angebotsnummer, `ZG-T24`) on the Bestellung, `RFF+ACW`
                    // (the ORDERS Bestellnummer, `ZG-T41`) on the
                    // Abbestellung.
                    let key = esa_korrelation_key(msg, pid);
                    // Consent can be revoked or expire between the Angebot and
                    // the Bestellung, and the registry is keyed on locations —
                    // so the location is read back off the running process.
                    let location = self.esa_location_of(&key).await;
                    let cmd = self.gate_esa_consent(msg, cmd, location.as_deref()).await;
                    // UC 4.1 Nr. 4 / Nr. 6 and UC 4.3 Nr. 2: 2 WT nach dem ÜT.
                    let due_at = fristen::deadline_at_werktage(
                        received_at,
                        mako_wim::wertebestellung::ANTWORT_FRIST_WT,
                        HolidayCalendar::BdewMaKo,
                    );
                    // Index the process under this ORDERS' own Belegnummer too:
                    // our ORDRSP answer echoes it in `RFF+ON`, and a later
                    // ORDCHG Stornierung references it in `RFF+ON` as well.
                    let order_belegnr = msg.message_ref();
                    self.resume_by_key_indexing::<mako_wim::wertebestellung::WimWertebestellungWorkflow>(inbound,
                        &key,
                        mako_wim::wertebestellung::WORKFLOW_NAME,
                        cmd,
                        &[(mako_wim::wertebestellung::ANTWORT_WINDOW_LABEL, due_at)],
                        &[order_belegnr],
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: mako_wim::wertebestellung::WORKFLOW_NAME,
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }

            // The ESA receives answers to its original price request, order or change.
            name if name == mako_wim::esa_wertebestellung::WORKFLOW_NAME => {
                if mako_wim::esa_wertebestellung::ESA_INBOUND_PIDS
                    .iter()
                    .any(|p| p.as_u32() == pid)
                {
                    let key = esa_korrelation_key(msg, pid);
                    if pid == 15003 && key.is_empty() {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                            reason: "no_correlation_key",
                        });
                    }
                    let cmd = adapters::esa_wertebestellung_registry().dispatch(raw, &fv)?;
                    let outcome = self
                        .resume_by_key::<mako_wim::esa_wertebestellung::EsaWertebestellungWorkflow>(
                            inbound,
                            &key,
                            mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                            cmd,
                        )
                        .await?;
                    // An ORDRSP 19011 answering a Bestellung is the moment the
                    // MSB's Angebot stops being an offer and becomes the price
                    // agreement — and it is the **only** price basis an ESA has
                    // for the INVOIC 31009 that follows (§35 MsbG leaves the
                    // Entgelt for a Zusatzleistung to be agreed per request;
                    // there is no published Preisblatt for a Kapitel-4.6
                    // Messprodukt). File it where `invoicd` looks.
                    if pid == mako_wim::esa_wertebestellung::BESTAETIGUNG_PID.as_u32() {
                        self.record_accepted_angebot(&key).await;
                    }
                    Ok(outcome)
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Preisanfrage REQOTE (PIDs 35001/35002/35004/35005) ────────────────────
            "wim-preisanfrage" => {
                if mako_wim::preisanfrage::REQOTE_PIDS.contains(&pid) {
                    let cmd = adapters::wim_preisanfrage_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Per-PID, from the same table processd sizes its operator
                    // queue by: 35001 → 4 WT, 35002 → 5 WT, 35005 → 5 WT.
                    // 35004 is GPKE Teil 3 and states no WiM window, so it
                    // carries no process deadline rather than a guessed one.
                    let deadlines = mako_wim::preisanfrage::antwort_frist_werktage(pid).map(|wt| {
                        (
                            mako_wim::preisanfrage::PREISANFRAGE_DEADLINE_LABEL,
                            fristen::deadline_at_werktage(
                                received_at,
                                wt,
                                HolidayCalendar::BdewMaKo,
                            ),
                        )
                    });
                    if pid == 35001 {
                        let AnyMessage::Reqote(request) = msg else {
                            return Err(EngineError::Deserialization(
                                "expected equipment takeover REQOTE".into(),
                            ));
                        };
                        let (sender, receiver) =
                            adapters::message_parties(msg).ok_or_else(|| {
                                EngineError::Deserialization(
                                    "equipment quotation requires both parties".into(),
                                )
                            })?;
                        let document = request
                            .bgm()
                            .and_then(|b| b.document_id.as_deref())
                            .filter(|v| !v.is_empty())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "missing equipment quotation document".into(),
                                )
                            })?;
                        let request_key =
                            format!("wim-equipment-request:{sender}:{receiver}:{document}");
                        let response_key = format!("wim-equipment-offer:{}", malo_id.as_str());
                        return self
                            .spawn_or_resume_keyed::<WimPreisanfrageWorkflow>(
                                inbound,
                                &request_key,
                                "wim-preisanfrage",
                                cmd,
                                &fv,
                                deadlines.as_slice(),
                                &[&response_key],
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    self.spawn_or_resume_guarded::<WimPreisanfrageWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-preisanfrage",
                        cmd,
                        &fv,
                        deadlines.as_slice(),
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else if mako_wim::preisanfrage::QUOTES_PIDS.contains(&pid) {
                    // QUOTES 15001/15002/15004/15005: the MSB's Angebot answering our REQOTE —
                    // resume the process by MaLo (QUOTES carries it in LOC).
                    let cmd = adapters::wim_preisanfrage_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<WimPreisanfrageWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-preisanfrage",
                        cmd,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "wim-preisanfrage",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Rechnungsabwicklung MSB über LF ──────────────────────────
            // ORDERS 17005 (Bestellung — terminal on receipt, nothing answers
            // it) and 17006 (Beendigung, either direction) spawn; ORDRSP
            // 19009/19010 answer a Beendigung *mako* sent and resume that
            // process by MaLo. Directions per BDEW PID overview 4.0 / AWH
            // Aktivitätsdiagramme WiM V1.3 Kap. 2.8–2.11 (EBDs E_0206/E_0209).
            "wim-rechnungsabwicklung" => {
                if mako_wim::RECHNUNGSABWICKLUNG_ORDERS_PIDS.contains(&pid) {
                    let cmd = adapters::wim_rechnungsabwicklung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Only the Beendigung 17006 opens a window. 17005 is
                    // itself the answer to the Angebot — receiving it is the
                    // arrangement taking effect and nothing replies to it, so a
                    // deadline there would expire on a settled process.
                    let deadlines = if pid == 17006 {
                        vec![(
                            mako_wim::RECHNUNGSABWICKLUNG_DEADLINE_LABEL,
                            fristen::deadline_at_werktage(
                                received_at,
                                fristen::antwort::RECHNUNGSABWICKLUNG_WERKTAGE,
                                HolidayCalendar::BdewMaKo,
                            ),
                        )]
                    } else {
                        Vec::new()
                    };
                    self.spawn_or_resume_guarded::<mako_wim::WimRechnungsabwicklungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-rechnungsabwicklung",
                        cmd,
                        &fv,
                        &deadlines,
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else if mako_wim::RECHNUNGSABWICKLUNG_ORDRSP_PIDS.contains(&pid)
                    || pid == mako_wim::rechnungsabwicklung::RECHNUNGSABWICKLUNG_ABLEHNUNG_PID
                {
                    // 19009/19010 answer a Beendigung mako sent; IFTSTA 21032 is
                    // the LF refusing an Angebot mako sent. Both resume — with
                    // no open Vorgang there is nothing being answered.
                    let cmd = adapters::wim_rechnungsabwicklung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<mako_wim::WimRechnungsabwicklungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-rechnungsabwicklung",
                        cmd,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "wim-rechnungsabwicklung",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Preisliste PRICAT (PIDs 27001–27003) ──────────────────────
            "wim-preisliste" => {
                if mako_wim::preisliste::PRICAT_PIDS.contains(&pid) {
                    let cmd = adapters::wim_preisliste_registry().dispatch(raw, &fv)?;
                    // A Preisliste is the sending MSB's.
                    let malo_id = extract_sender_key(msg);
                    // Price list is a publish-only workflow; no statutory deadline.
                    self.spawn_or_resume_guarded::<WimPreislisteWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "wim-preisliste",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "wim-preisliste",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Technikänderung ──────────────────────────────────────────
            // MSB side: an inbound ORDERS 17011 (NB, LF an MSB) opens the MSB's
            // process under the sender and the Dokumentennummer
            // (`technik_aenderung::auftrag_key`), indexed under the
            // Messlokation too, with the 10-WT window of WiM Teil 1 Kap.
            // 3.3.1.2 / 3.3.2.2 Nr. 2 from `mako_fristen::antwort`. 17118 has no
            // MSB-side receiver here (it is GPKE Teil 3's, answered by 19127)
            // and stays in `SEND_ONLY_PIDS`.
            //
            // Requester side: ORDRSP 19005/19006 close an order **we** sent —
            // resume, never spawn. An answer with no open order is Skipped
            // rather than creating an orphan stream.
            "wim-technik-aenderung" => {
                if mako_wim::technik_aenderung::RECEIVE_ORDERS_PIDS.contains(&pid) {
                    let cmd = adapters::wim_technik_aenderung_registry().dispatch(raw, &fv)?;
                    let sender = extract_sender_mp_id(msg);
                    let nummer = match msg {
                        AnyMessage::Orders(o) => o
                            .segments()
                            .iter()
                            .find(|s| s.tag == "BGM")
                            .and_then(|s| s.component_str(1, 0))
                            .unwrap_or("")
                            .to_owned(),
                        _ => String::new(),
                    };
                    let key = if nummer.is_empty() {
                        String::new()
                    } else {
                        mako_wim::technik_aenderung::auftrag_key(sender.as_str(), &nummer)
                    };
                    let lokation = extract_malo_from_msg(msg);
                    let extra: Vec<&str> = [lokation.as_str()]
                        .into_iter()
                        .filter(|l| !l.is_empty())
                        .collect();
                    let frist: Vec<(&'static str, time::OffsetDateTime)> =
                        mako_wim::technik_aenderung::eingang_antwortfrist(pid, received_at)
                            .map(|due| (mako_wim::technik_aenderung::EINGANG_WINDOW_LABEL, due))
                            .into_iter()
                            .collect();
                    self.spawn_or_resume_keyed::<WimTechnikAenderungWorkflow>(
                        inbound,
                        &key,
                        "wim-technik-aenderung",
                        cmd,
                        &fv,
                        &frist,
                        &extra,
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else if mako_wim::TECHNIK_AENDERUNG_ORDRSP_PIDS.contains(&pid) {
                    // The 19005/19006 carries no Lokation: it names the 17011 by
                    // its BGM DE 1004 in SG1 RFF+ON (ORDRSP AHB 1.1b Kap. 4.12,
                    // Hinweise [513] / [543]), the key the sent Auftrag runs under.
                    let cmd = adapters::wim_technik_aenderung_registry().dispatch(raw, &fv)?;
                    let order_ref = extract_order_ref_from_msg(msg);
                    self.resume_by_key::<WimTechnikAenderungWorkflow>(
                        inbound,
                        &order_ref,
                        "wim-technik-aenderung",
                        cmd,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "wim-technik-aenderung",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── WiM Weiterverpflichtung (ORDERS 17002 → ORDRSP 19003/19004) ──
            //
            // NB → MSBA: keep operating a Messlokation whose Abmeldung has no
            // successor yet (WiM Teil 1 Kap. 2.4.2 Nr. 5). The MSBA answers
            // within **one** Werktag out of `E_0203`.
            mako_wim::weiterverpflichtung::WORKFLOW_NAME => match pid {
                mako_wim::weiterverpflichtung::AUFTRAG_PID => {
                    let cmd = adapters::wim_weiterverpflichtung_registry(self.sparte_of(msg))
                        .dispatch(raw, &fv)?;
                    let mako_wim::WeiterverpflichtungCommand::ReceiveAuftrag { melo_id, .. } = &cmd
                    else {
                        unreachable!("the adapter builds ReceiveAuftrag");
                    };
                    let key = melo_id.as_str().to_owned();
                    // One Werktag, from the same table `processd` sizes its
                    // operator queue by and raises the breach against.
                    let process_due_at = antwort_due_at(pid, received_at);
                    self.spawn_or_resume_guarded::<WimWeiterverpflichtungWorkflow>(
                        inbound,
                        &key,
                        mako_wim::weiterverpflichtung::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[(
                            mako_wim::WEITERVERPFLICHTUNG_ANTWORT_WINDOW_LABEL,
                            process_due_at,
                        )],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                // 19003/19004 are *our* answer, rendered from the outbox. An
                // inbound one would be a counterparty answering an order we
                // never sent in this role, so it is skipped rather than
                // resuming a process it does not belong to.
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: mako_wim::weiterverpflichtung::WORKFLOW_NAME,
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── WiM Ersteinbau eines iMS (WiM Strom Teil 1 Kap. 3.5) ─────────
            //
            // WiM Teil 1 Kap. 3.5.2 distinguishes the answer from the LF/NB notices.
            mako_wim::ersteinbau::WORKFLOW_NAME => {
                use mako_wim::ersteinbau::{self, WimErsteinbauWorkflow};
                let AnyMessage::Iftsta(i) = msg else {
                    return Err(EngineError::Deserialization("expected IFTSTA".into()));
                };
                let Some((sender, receiver)) = adapters::iftsta_parties(i) else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: ersteinbau::WORKFLOW_NAME,
                        reason: "ambiguous_ersteinbau_parties",
                    });
                };
                if self.mp_id_registry.as_ref().is_some_and(|r| {
                    r.is_own_mp_id(sender)
                        && (r.sparte_of(sender) != Some(crate::party_registry::RoleSparte::Strom)
                            || r.ahb_rolle(sender) != Some("MSB"))
                }) {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: ersteinbau::WORKFLOW_NAME,
                        reason: "unsupported_ersteinbau_sender",
                    });
                }
                let role = self
                    .mp_id_registry
                    .as_ref()
                    .filter(|r| {
                        r.sparte_of(receiver) == Some(crate::party_registry::RoleSparte::Strom)
                    })
                    .and_then(|r| r.ahb_rolle(receiver));
                match pid {
                    ersteinbau::SCHEITERN_PID if role == Some("MSB") => {
                        let name = ersteinbau::WORKFLOW_NAME;
                        let (Some(location), Some(failure)) = (
                            adapters::single_iftsta_location(i),
                            adapters::wmsb_failure(i, mako_fristen::berlin_date(received_at)),
                        ) else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "invalid_wmsb_failure",
                            });
                        };
                        let mut candidates = Vec::new();
                        for id in self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, location)
                            .await?
                        {
                            if id.workflow_id.name.as_ref() != name {
                                continue;
                            }
                            let process = Process::<WimErsteinbauWorkflow, _>::from_identity(
                                self.store.clone(),
                                id.clone(),
                            );
                            if matches!(process.state().await?.offen(), ersteinbau::ErsteinbauState::Eigenausbau(data)
                                if data.seite == ersteinbau::Seite::Gmsb && data.gmsb.as_str() == receiver && data.wmsb.as_str() == sender
                                && data.wmsb_failure.as_ref().is_none_or(|recorded| recorded.reference == failure.reference))
                            {
                                candidates.push(id);
                            }
                        }
                        let identity = match response_identity(candidates, name) {
                            Ok(id) => id,
                            Err(outcome) => return Ok(outcome),
                        };
                        let command = ersteinbau::ErsteinbauCommand::ReceiveWmsbFailure {
                            gmsb: mako_engine::types::MarktpartnerCode::new(receiver),
                            wmsb: mako_engine::types::MarktpartnerCode::new(sender),
                            melo: mako_engine::types::MeLo::new(location),
                            failure,
                            message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                        };
                        self.resume_identity::<WimErsteinbauWorkflow>(
                            inbound, name, identity, command,
                        )
                        .await
                    }
                    ersteinbau::VORABINFORMATION_PID => {
                        if sender == receiver {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "ersteinbau_parties_identical",
                            });
                        }
                        let Some(role @ ("LF" | "NB" | "MSB")) = role else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "unsupported_ersteinbau_recipient",
                            });
                        };
                        if adapters::ersteinbau_status(i, "Z17").is_none() {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "not_single_ims_vorabinformation",
                            });
                        }
                        let cmd = adapters::wim_ersteinbau_registry(role).dispatch(raw, &fv)?;
                        let melo = extract_malo_from_msg(msg);
                        if melo
                            .as_str()
                            .parse::<rubo4e::identifiers::MeloId>()
                            .is_err()
                        {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "no_correlation_key",
                            });
                        }
                        let ersteinbau::ErsteinbauCommand::ReceiveVorabinformation {
                            referenz,
                            information_an,
                            validation_passed,
                            ..
                        } = &cmd
                        else {
                            return Err(EngineError::Deserialization(
                                "expected 21029 announcement".into(),
                            ));
                        };
                        let key = crate::orchestrator::market_reference::announcement(
                            Direction::Inbound,
                            sender,
                            receiver,
                            role,
                            referenz,
                        )
                        .key(melo.as_str());
                        let window = if information_an.is_none() && *validation_passed {
                            let due =
                                ersteinbau::antwort_deadline(received_at).ok_or_else(|| {
                                    EngineError::Deserialization(
                                        "no answer window for the wMSB Ersteinbau notice".into(),
                                    )
                                })?;
                            Some((ersteinbau::ANTWORT_WINDOW_LABEL, due))
                        } else {
                            None
                        };
                        let location = adapters::announcement_location(receiver, melo.as_str());
                        let _guard = self.key_locks.acquire(&location).await;
                        self.spawn_or_resume_keyed::<WimErsteinbauWorkflow>(
                            inbound,
                            &key,
                            ersteinbau::WORKFLOW_NAME,
                            cmd,
                            &fv,
                            window.as_slice(),
                            &[&location],
                            Some(ersteinbau::ErsteinbauState::occupies_announcement_key),
                        )
                        .await
                    }
                    // 21030/21031 answer a Vorabinformation **we** sent. With no
                    // open Vorgang they are skipped rather than spawning an orphan
                    // — an answer to a rollout nobody announced decides nothing.
                    mako_wim::ersteinbau::ZUSTIMMUNG_PID | mako_wim::ersteinbau::ABLEHNUNG_PID => {
                        if role != Some("MSB") {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "unsupported_ersteinbau_recipient",
                            });
                        }
                        let Some(reference) = adapters::iftsta_answer_ref(i) else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "no_correlation_key",
                            });
                        };
                        let melo_id = extract_malo_from_msg(msg);
                        let key = crate::orchestrator::market_reference::announcement(
                            Direction::Outbound,
                            receiver,
                            sender,
                            "MSB",
                            &reference,
                        )
                        .key(melo_id.as_str());
                        let ids = self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &key)
                            .await?;
                        let mut matches = ids
                            .into_iter()
                            .filter(|id| id.workflow_id.name.as_ref() == ersteinbau::WORKFLOW_NAME);
                        let Some(identity) = matches.next() else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "process_not_found",
                            });
                        };
                        if matches.next().is_some() {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: "ambiguous_announcement",
                            });
                        }
                        let cmd = adapters::wim_ersteinbau_registry("MSB")
                            .dispatch(msg, &identity.workflow_id.format_version)?;
                        self.resume_identity::<WimErsteinbauWorkflow>(
                            inbound,
                            ersteinbau::WORKFLOW_NAME,
                            identity,
                            cmd,
                        )
                        .await
                    }
                    _ => Ok(IngestOutcome::Skipped {
                        workflow_name: mako_wim::ersteinbau::WORKFLOW_NAME,
                        reason: "pid_not_in_dispatch_table",
                    }),
                }
            }
            wf_name => unknown_workflow_skip(wf_name, pid),
        }
    }
}
