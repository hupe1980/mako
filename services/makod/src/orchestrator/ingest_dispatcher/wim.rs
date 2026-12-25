//! WiM Strom ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery, extraction helpers, and the consent gate live in `super`.

use super::*;
use mako_service::market_reference::Direction;

impl EdifactIngestDispatcher {
    /// The one confirmed Gerätewechsel at the MSBA `receiver` that takes
    /// `meldung` ([`mako_wim::geraeteubernahme::GeraeteubernahmeState::nimmt_nachlauf`]);
    /// `None` when no chain or several do.
    pub(super) async fn geraetewechsel_chain(
        &self,
        meldung: &mako_wim::geraeteubernahme::Nachlaufmeldung,
        sender: &str,
        receiver: &str,
        location: &str,
        dokument: &str,
    ) -> Result<Option<ProcessIdentity>, EngineError> {
        use mako_wim::geraeteubernahme::{WORKFLOW_NAME, wechsel_key};
        let mut takers = Vec::new();
        for identity in self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant_id, &wechsel_key(receiver, location))
            .await?
        {
            if identity.workflow_id.name.as_ref() == WORKFLOW_NAME
                && Process::<WimGeraeteubernahmeWorkflow, _>::from_identity(
                    Arc::clone(&self.store),
                    identity.clone(),
                )
                .state()
                .await?
                .nimmt_nachlauf(meldung, sender, receiver, location, dokument)
            {
                takers.push(identity);
            }
        }
        takers.dedup_by_key(|id| id.process_id);
        Ok(match <[_; 1]>::try_from(takers) {
            Ok([identity]) => Some(identity),
            Err(_) => None,
        })
    }

    /// WiM Teil 1 Kap. 3.1.2 Nr. 5 (S. 47–48) and AWH WiM Gas 2.0 Kap. 4.1.2
    /// Nr. 5 (S. 50): a Zählerstand MSCONS (13017 Strom, 13002 Gas) the MSBN
    /// sends after the Ausbau is also a step of the Gerätewechsel it
    /// follows. The reading keeps its own process on `gpke-messwerte` resp.
    /// `geli-gas-mscons`; this only records it on the one confirmed chain of
    /// the same parties, Messlokation and Sparte (SR-1402), measured on the
    /// original receipt. It writes no outbox — the reading's own process
    /// answers it — and a repeat changes nothing, so it runs before that
    /// dispatch and a redelivery after a failure cannot lose it.
    pub(super) async fn zaehlerstand_an_geraetewechsel(
        &self,
        msg: &AnyMessage,
        pid: u32,
        received_at: OffsetDateTime,
    ) -> Result<(), EngineError> {
        if !matches!((pid, msg), (13_017 | 13_002, AnyMessage::Mscons(_)))
            || !adapters::ahb_verdict(msg).0
        {
            return Ok(());
        }
        let Some((sender, receiver)) = adapters::message_parties(msg) else {
            return Ok(());
        };
        let mut locations = msg
            .segments()
            .iter()
            .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"))
            .filter_map(|s| s.component_str(1, 0));
        let (Some(location), None) = (locations.next(), locations.next()) else {
            return Ok(());
        };
        let Some(dokument) = adapters::document_number(msg) else {
            return Ok(());
        };
        let meldung = mako_wim::geraeteubernahme::Nachlaufmeldung::Zaehlerstand { pid };
        let Some(identity) = self
            .geraetewechsel_chain(&meldung, sender, receiver, location, dokument)
            .await?
        else {
            return Ok(());
        };
        Process::<WimGeraeteubernahmeWorkflow, Arc<SlateDbStore>>::from_identity(
            Arc::clone(&self.store),
            identity,
        )
        .run(
            mako_wim::GeraeteubernahmeCommand::ReceiveNachlauf {
                meldung,
                sender: mako_engine::types::MarktpartnerCode::new(sender),
                receiver: mako_engine::types::MarktpartnerCode::new(receiver),
                location: mako_engine::types::MeLo::new(location),
                dokument: dokument.to_owned(),
                received_at,
            },
            RunOptions::system()
                .received_at(received_at)
                .snapshot(&self.snap_store, self.snapshot_interval),
        )
        .await?;
        Ok(())
    }

    /// ORDERS AHB 1.1b Kap. 4.15 identifies the offer by AAG and the order by ACW.
    async fn resume_esa_order(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        pid: u32,
        cmd: mako_wim::wertebestellung::WertebestellungCommand,
    ) -> Result<IngestOutcome, EngineError> {
        use mako_wim::wertebestellung::{WORKFLOW_NAME, WimWertebestellungWorkflow};
        let key = esa_korrelation_key(msg, pid);
        if key.is_empty() {
            return Ok(IngestOutcome::Skipped {
                workflow_name: WORKFLOW_NAME,
                reason: "no_correlation_key",
            });
        }
        let receipt = match self.market_document_receipt(msg, WORKFLOW_NAME).await? {
            Ok(receipt) => receipt,
            Err(outcome) => return Ok(outcome),
        };
        let candidates = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant_id, &key)
            .await?;
        let identity = match response_identity(candidates, WORKFLOW_NAME) {
            Ok(identity) => identity,
            Err(outcome) => return Ok(outcome),
        };
        let mut keys = vec![receipt.address.as_str(), receipt.contents.as_str()];
        let order_key;
        let cmd = if pid == 17007 {
            let Some(((esa, msb), document)) =
                adapters::message_parties(msg).zip(adapters::document_number(msg))
            else {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: WORKFLOW_NAME,
                    reason: "invalid_order_reference",
                });
            };
            order_key = super::super::market_reference::esa_document_key(esa, msb, pid, document);
            keys.push(order_key.as_str());
            let process = Process::<WimWertebestellungWorkflow, _>::from_identity(
                self.store.clone(),
                identity.clone(),
            );
            let state = process.state().await?;
            let Some(data) = state.data().filter(|d| !d.lokations_id.trim().is_empty()) else {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: WORKFLOW_NAME,
                    reason: "missing_offer_location",
                });
            };
            self.gate_esa_consent(msg, cmd, &data.lokations_id).await
        } else {
            cmd
        };
        self.resume_indexed_identity::<WimWertebestellungWorkflow>(
            inbound,
            WORKFLOW_NAME,
            identity,
            cmd,
            &keys,
        )
        .await
    }

    async fn resume_wim_document<W: Workflow>(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        key: &str,
        name: &'static str,
        command: W::Command,
        next: Option<&str>,
    ) -> Result<IngestOutcome, EngineError>
    where
        W::Command: Clone,
        W::State: serde::Serialize,
    {
        let receipt = match self.market_document_receipt(msg, name).await? {
            Ok(receipt) => receipt,
            Err(outcome) => return Ok(outcome),
        };
        let mut keys = vec![receipt.address.as_str(), receipt.contents.as_str()];
        keys.extend(next);
        self.resume_by_key_indexing::<W>(inbound, key, name, command, &[], &keys)
            .await
    }

    /// ORDERS AHB 1.1b ch. 4.14.1 p. 92 and IFTSTA AHB 2.1 ch. 6.8 p. 38 identify the same offer.
    async fn billing_offer_decision(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        pid: u32,
    ) -> Result<IngestOutcome, EngineError> {
        use crate::orchestrator::market_reference::{
            billing_offer_key, header_order_reference, quotation_parties_location,
        };
        use mako_wim::preisanfrage::PreisanfrageState;
        use mako_wim::rechnungsabwicklung::{AngebotHerkunft, angebot_ablehnung_ebd};
        let workflow = mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME;
        let address = match msg {
            AnyMessage::Orders(order)
                if pid == 17005
                    && order.bgm().is_some_and(|b| b.document_code == "Z29")
                    && adapters::order_mode(msg) == Some(mako_wim::esa::Abonnement::StartAbo) =>
            {
                quotation_parties_location(msg)
                    .zip(header_order_reference(msg, "AAG"))
                    .map(|((lf, msb, location), document)| (lf, msb, location, document, None))
            }
            AnyMessage::Iftsta(report) if pid == 21032 => report
                .billing_offer_refusal()
                .and_then(|r| Some((r.sender, r.receiver, r.location?, r.request, Some(r.tree)))),
            _ => None,
        };
        let Some((lf, msb, location, document, tree)) = address else {
            return Ok(IngestOutcome::Skipped {
                workflow_name: workflow,
                reason: "invalid_offer_reference",
            });
        };
        let key = billing_offer_key(msb, lf, location, document);
        let mut originals = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant_id, &key)
            .await?;
        originals.retain(|i| i.workflow_id.name.as_ref() == mako_wim::PREISANFRAGE_WORKFLOW_NAME);
        let [original] = originals.as_slice() else {
            return Ok(IngestOutcome::Skipped {
                workflow_name: workflow,
                reason: if originals.is_empty() {
                    "process_not_found"
                } else {
                    "ambiguous_market_reference"
                },
            });
        };
        let fv = original.workflow_id.format_version.clone();
        if let Some(tree) = tree {
            let process = Process::<WimPreisanfrageWorkflow, _>::from_identity(
                self.store.clone(),
                original.clone(),
            );
            let origin = match process.state().await?.offen() {
                PreisanfrageState::BillingOfferSent { .. } => AngebotHerkunft::AngebotDurchMsb,
                _ => AngebotHerkunft::AnfrageDurchLf,
            };
            if tree != angebot_ablehnung_ebd(origin) {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: workflow,
                    reason: "wrong_offer_decision_tree",
                });
            }
        }
        let cmd =
            adapters::wim_rechnungsabwicklung_registry(inbound.received_at).dispatch(msg, &fv)?;
        if matches!(
            cmd,
            mako_wim::RechnungsabwicklungCommand::ReceiveOrders {
                validation_passed: false,
                ..
            }
        ) {
            return Ok(IngestOutcome::Skipped {
                workflow_name: workflow,
                reason: "invalid_offer_acceptance",
            });
        }
        let receipt = match self.market_document_receipt(msg, workflow).await? {
            Ok(receipt) => receipt,
            Err(outcome) => return Ok(outcome),
        };
        self.spawn_or_resume_keyed::<mako_wim::WimRechnungsabwicklungWorkflow>(
            inbound,
            &key,
            workflow,
            cmd,
            &fv,
            &[],
            &[location, &receipt.address, &receipt.contents],
            Some(occupied_by_own_reference),
        )
        .await
    }

    async fn esa_value_delivery(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        fv: &FormatVersion,
    ) -> Result<IngestOutcome, EngineError> {
        use mako_wim::esa_wertebestellung::{
            EsaWertebestellungCommand, EsaWertebestellungWorkflow, ValueDelivery, WORKFLOW_NAME,
        };
        let refuse = |reason| IngestOutcome::Skipped {
            workflow_name: WORKFLOW_NAME,
            reason,
        };
        let key = esa_korrelation_key(msg, 13027);
        let Some(((msb, esa), doc)) =
            adapters::message_parties(msg).zip(adapters::document_number(msg))
        else {
            return Ok(refuse("no_correlation_key"));
        };
        let Some(order) = crate::orchestrator::market_reference::header_order_reference(msg, "AGI")
        else {
            return Ok(refuse("no_correlation_key"));
        };
        if key.is_empty() {
            return Ok(refuse("no_correlation_key"));
        }
        let mako_gpke::MesswerteLieferungCommand::ReceiveMscons {
            location_id,
            document_date,
            reads,
            zaehlerstaende,
            validation_passed,
            ..
        } = adapters::gpke_messwerte_registry().dispatch(msg, fv)?;
        if !validation_passed
            || reads.is_empty()
            || !adapters::only_delivery_location(msg, location_id.as_str())
        {
            return Ok(refuse("invalid_esa_reading_delivery"));
        }
        let command = EsaWertebestellungCommand::ReceiveDelivery(Box::new(ValueDelivery {
            msb: mako_engine::types::MarktpartnerCode::new(msb),
            esa: mako_engine::types::MarktpartnerCode::new(esa),
            location: location_id,
            order: order.into(),
            document: mako_engine::types::MessageRef::new(doc),
            date: document_date,
            reads,
            register_reads: zaehlerstaende,
        }));
        self.resume_wim_document::<EsaWertebestellungWorkflow>(
            inbound,
            msg,
            &key,
            WORKFLOW_NAME,
            command,
            None,
        )
        .await
    }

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
                    let mako_wim::DeviceChangeCommand::ReceiveUtilmd {
                        ref melo_id,
                        ref sender,
                        ref receiver,
                        ref document_number,
                        ref vorgangsnummer,
                        ..
                    } = cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected a WiM request".into(),
                        ));
                    };
                    let melo = melo_id.as_str().to_owned();
                    let reference = crate::orchestrator::market_reference::device_change(
                        pid,
                        sender.as_str(),
                        receiver.as_str(),
                        document_number,
                        vorgangsnummer.as_deref().unwrap_or_default(),
                    );
                    // A Gas Kündigung or Anmeldung may name the Gerät or, for a
                    // Neuanlage, only the address (UTILMD AHB Gas 1.2 Kap.
                    // 6.1–6.2, `[77]`/`[78]`): its reference alone finds it.
                    let ohne_melo = matches!(pid, 44_039 | 44_042);
                    let Some(reference) = reference.filter(|_| ohne_melo || !melo.is_empty())
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::WORKFLOW_NAME,
                            reason: "no_correlation_key",
                        });
                    };
                    let location = [melo.as_str()];
                    // A location is a lookup index. Only the addressed original owns the stream.
                    self.spawn_or_resume_keyed::<WimDeviceChangeWorkflow>(
                        inbound,
                        &reference.key(&melo),
                        mako_wim::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[],
                        if melo.is_empty() { &[] } else { &location },
                        Some(occupied_by_own_reference),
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
                    if order.pruefidentifikator.as_u32() != request
                        || order.incoming_msb.as_str() != requester
                        || order.grid_operator.as_str() != responder
                        || order.vorgangsnummer.as_deref() != Some(original)
                    {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "assignment_order_mismatch",
                        });
                    }
                    let mut targets = transaction
                        .locations
                        .iter()
                        .filter(|loc| loc.qualifier == qualifier);
                    if targets.next().and_then(|loc| loc.location_id.as_deref())
                        != Some(order.melo_id.as_str())
                        || targets.next().is_some()
                    {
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
                p @ (21007 | 21009..=21013 | 21015 | 21018 | 21036) => {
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
                    let role = self.rolle_des_empfaengers(msg);
                    use crate::party_registry::RoleSparte;
                    let sector = match self
                        .mp_id_registry
                        .as_ref()
                        .and_then(|r| r.sparte_of(receiver))
                    {
                        Some(RoleSparte::Strom) => Some(mako_engine::types::Sparte::Strom),
                        Some(RoleSparte::Gas) => Some(mako_engine::types::Sparte::Gas),
                        Some(RoleSparte::Both) | None => None,
                    };
                    let Some(detail) =
                        adapters::device_status(status, p, role, received_at, sector)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name,
                            reason: "invalid_status_transaction",
                        });
                    };
                    let previous_operator = self.mp_id_registry.as_ref().is_some_and(|r| {
                        r.mp_id_for_role("AMSB") == Some(receiver)
                            && r.mp_id_for_role("NMSB") != Some(receiver)
                    });
                    // WiM Teil 1 Kap. 3.1.2 Nr. 3 and 6 (S. 46–48): the MSBA's
                    // 21010 and 21036 are steps of the Gerätewechsel it confirmed.
                    // Exactly one such chain takes it; none or several leave the
                    // notice independent below rather than guess.
                    let nachlauf = match (p, detail.removal.as_ref()) {
                        (21_010, _) if previous_operator => {
                            Some(mako_wim::geraeteubernahme::Nachlaufmeldung::Uebernahme)
                        }
                        (21_036, Some(removal)) => {
                            Some(mako_wim::geraeteubernahme::Nachlaufmeldung::Ausbau {
                                removed_at: removal.removed_at,
                            })
                        }
                        _ => None,
                    };
                    if let Some(meldung) = nachlauf
                        && let Some(dokument) = adapters::document_number(msg)
                        && let Some(identity) = self
                            .geraetewechsel_chain(
                                &meldung,
                                sender,
                                receiver,
                                detail.location.as_str(),
                                dokument,
                            )
                            .await?
                    {
                        let cmd = mako_wim::GeraeteubernahmeCommand::ReceiveNachlauf {
                            meldung,
                            sender: mako_engine::types::MarktpartnerCode::new(sender),
                            receiver: mako_engine::types::MarktpartnerCode::new(receiver),
                            location: detail.location.clone(),
                            dokument: dokument.to_owned(),
                            received_at,
                        };
                        return self
                            .resume_identity::<WimGeraeteubernahmeWorkflow>(
                                inbound,
                                mako_wim::geraeteubernahme::WORKFLOW_NAME,
                                identity,
                                cmd,
                            )
                            .await;
                    }
                    let independent = matches!(p, 21007 | 21015 | 21018 | 21036)
                        || (matches!(p, 21011 | 21013) && role == Some("LF"))
                        || (matches!(p, 21010 | 21011 | 21013) && previous_operator);
                    if independent {
                        let receipt = match self.market_document_receipt(msg, workflow_name).await?
                        {
                            Ok(receipt) => receipt,
                            Err(outcome) => return Ok(outcome),
                        };
                        let cmd = adapters::wim_status_notice(
                            msg,
                            mako_engine::types::Pruefidentifikator::new(p)
                                .map_err(EngineError::Deserialization)?,
                            Some(detail),
                        )?;
                        return self
                            .spawn_or_resume_keyed::<WimDeviceChangeWorkflow>(
                                inbound,
                                &receipt.address,
                                workflow_name,
                                cmd,
                                &fv,
                                &[],
                                &[&receipt.contents],
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    let location = detail.location.as_str();
                    let answer_to = detail
                        .original_document
                        .zip(detail.original_transaction)
                        .map(|(d, v)| mako_wim::geraetewechsel::IftstaReferenz {
                            dokumentennummer: d,
                            vorgangsnummer: v,
                        });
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
                // IFTSTA AHB 2.1 pp. 17, 23, 29; 2.0h p. 33; UTILMD Gas 1.2 ch. 6.4.
                44183 => {
                    let workflow = mako_wim::WORKFLOW_NAME;
                    let receipt = match self.market_document_receipt(msg, workflow).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    let cmd = adapters::wim_registry(received_at).dispatch(raw, &fv)?;
                    self.spawn_or_resume_keyed::<WimDeviceChangeWorkflow>(
                        inbound,
                        &receipt.address,
                        workflow,
                        cmd,
                        &fv,
                        &[],
                        &[&receipt.contents],
                        Some(occupied_by_own_reference),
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
                        bezug,
                        ..
                    } = &cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected the MSBN's ORDERS".into(),
                        ));
                    };
                    // The 21010, 21036 and Zählerstand after a confirmed 17009
                    // name no ORDERS; they find the chain by MSBA and MeLo.
                    let wechsel = match bezug {
                        mako_wim::geraeteubernahme::Bestellbezug::Wechsel {
                            melo_id: Some(melo),
                            ..
                        } => mako_wim::geraeteubernahme::wechsel_key(
                            receiver.as_str(),
                            melo.as_str(),
                        ),
                        _ => String::new(),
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
                    self.spawn_or_resume_keyed::<WimGeraeteubernahmeWorkflow>(
                        inbound,
                        &key,
                        "wim-geraeteubernahme",
                        cmd,
                        &fv,
                        &[],
                        &[wechsel.as_str()],
                        // The crate publishes the verdict; a local `!is_terminal()`
                        // would be a second definition of the same domain fact,
                        // and it differs — `New` occupies nothing.
                        Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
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
                    let (key, document_lookup) = inbound_invoice_keys(msg);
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
                    self.spawn_or_resume_keyed::<WimInvoicWorkflow>(
                        inbound,
                        &key,
                        "wim-invoic",
                        cmd,
                        &fv,
                        &[(mako_wim::INVOIC_SETTLEMENT_WINDOW_LABEL, due_at)],
                        &[&document_lookup],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                // REMADV 33001–33004 (payer → MSB invoicer: payment confirmation
                // or itemized rejection) resume the billing process by the original
                // 31009 invoice number (SG5 DOC DE1004). 33003/33004 are the Strom
                // itemized Abweisungen owned by mako-wim.
                33001..=33004 => {
                    let cmd = adapters::wim_invoic_remadv_registry().dispatch(raw, &fv)?;
                    let invoice_ref = invoice_reply_key(msg);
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
                    let invoice_ref = invoice_reply_key(msg);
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
            "wim-insrpt" => {
                let workflow = mako_wim::INSRPT_WORKFLOW_NAME;
                let AnyMessage::Insrpt(report) = msg else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: workflow,
                        reason: "invalid_inspection_report",
                    });
                };
                let Some(tx) = report.transaction(pid) else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: workflow,
                        reason: "invalid_inspection_transaction",
                    });
                };
                let cmd = adapters::wim_insrpt_registry(
                    received_at,
                    self.sparte_of(msg),
                    mako_fristen::antwort::Messtechnik::RlmOderImsMsHs,
                )
                .dispatch(msg, &fv)?;
                use crate::orchestrator::market_reference::inspection_key;
                let own = inspection_key(
                    Direction::Inbound,
                    pid,
                    tx.sender,
                    tx.receiver,
                    (tx.location, tx.affected_meter),
                    tx.transaction,
                );
                if matches!(pid, 23001 | 23005 | 23011) {
                    let receipt = match self.market_document_receipt(msg, workflow).await? {
                        Ok(r) => r,
                        Err(out) => return Ok(out),
                    };
                    return self
                        .spawn_or_resume_keyed::<WimInsrptWorkflow>(
                            inbound,
                            &own,
                            workflow,
                            cmd,
                            &fv,
                            &[],
                            &[tx.location, &receipt.address, &receipt.contents],
                            Some(occupied_by_own_reference),
                        )
                        .await;
                }
                let Some(original) = tx.original else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: workflow,
                        reason: "missing_inspection_reference",
                    });
                };
                let key = match pid {
                    23003 | 23004 => inspection_key(
                        Direction::Outbound,
                        23001,
                        tx.receiver,
                        tx.sender,
                        (tx.location, tx.affected_meter),
                        original,
                    ),
                    23008 => inspection_key(
                        Direction::Inbound,
                        23004,
                        tx.sender,
                        tx.receiver,
                        (tx.location, tx.affected_meter),
                        original,
                    ),
                    23009 => inspection_key(
                        Direction::Inbound,
                        23005,
                        tx.sender,
                        tx.receiver,
                        (tx.location, tx.affected_meter),
                        original,
                    ),
                    23012 => inspection_key(
                        Direction::Inbound,
                        23011,
                        tx.sender,
                        tx.receiver,
                        (tx.location, tx.affected_meter),
                        original,
                    ),
                    _ => {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: workflow,
                            reason: "pid_not_in_dispatch_table",
                        });
                    }
                };
                self.resume_wim_document::<WimInsrptWorkflow>(
                    inbound,
                    msg,
                    &key,
                    workflow,
                    cmd,
                    (pid == 23004).then_some(own.as_str()),
                )
                .await
            }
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
                        esa,
                        msb,
                        lokations_id,
                        gegenstand,
                        ..
                    } = &cmd
                    else {
                        return Err(mako_engine::error::EngineError::Deserialization(
                            "35003 requires a Werteanfrage".into(),
                        ));
                    };
                    if self
                        .mp_id_registry
                        .as_ref()
                        .is_some_and(|registry| registry.ahb_rolle(msb.as_str()) != Some("MSB"))
                    {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::wertebestellung::WORKFLOW_NAME,
                            reason: "unaddressed_recipient",
                        });
                    }
                    let original = super::super::market_reference::received_esa_request_key(
                        esa.as_str(),
                        msb.as_str(),
                        document_number,
                    );
                    let location = lokations_id.clone();
                    let subscription_key =
                        mako_wim::esa::business_key(&location, &gegenstand.messprodukt);
                    // Revocation and a rejected framework agreement have distinct E_0252 codes.
                    let cmd = self.gate_esa_consent(msg, cmd, &location).await;
                    self.spawn_or_resume_keyed::<mako_wim::wertebestellung::WimWertebestellungWorkflow>(inbound,
                        &original,
                        mako_wim::wertebestellung::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[],
                        &[subscription_key.as_str(), location.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else if pid == mako_wim::wertebestellung::STORNIERUNG_PID.as_u32() {
                    // ORDCHG AHB 1.1 ch. 3.2 associates the change with the original ORDERS.
                    let cmd =
                        adapters::wim_wertebestellung_registry(received_at).dispatch(raw, &fv)?;
                    let key = esa_korrelation_key(msg, pid);
                    self.resume_wim_document::<mako_wim::wertebestellung::WimWertebestellungWorkflow>(inbound,
                        msg,
                        &key,
                        mako_wim::wertebestellung::WORKFLOW_NAME,
                        cmd,
                        None,
                    )
                    .await
                } else if pid == mako_wim::wertebestellung::BESTELLUNG_PID.as_u32()
                    || pid == mako_wim::wertebestellung::ABBESTELLUNG_PID.as_u32()
                {
                    let cmd =
                        adapters::wim_wertebestellung_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_esa_order(inbound, msg, pid, cmd).await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: mako_wim::wertebestellung::WORKFLOW_NAME,
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }

            // The ESA receives answers to its original price request, order or change.
            name if name == mako_wim::esa_wertebestellung::WORKFLOW_NAME => {
                if pid == 13027 {
                    return self.esa_value_delivery(inbound, msg, &fv).await;
                }
                if mako_wim::esa_wertebestellung::ESA_INBOUND_PIDS
                    .iter()
                    .any(|p| p.as_u32() == pid)
                    || pid == mako_wim::wertebestellung::ANFRAGE_ABLEHNUNG_PID.as_u32()
                {
                    let key = esa_korrelation_key(msg, pid);
                    if key.is_empty() {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                            reason: "no_correlation_key",
                        });
                    }
                    let cmd = adapters::esa_wertebestellung_registry().dispatch(raw, &fv)?;
                    use mako_wim::esa_wertebestellung::EsaWertebestellungWorkflow;
                    let outcome = if matches!(pid, 15003 | 21033) {
                        self.resume_by_key::<EsaWertebestellungWorkflow>(
                            inbound,
                            &key,
                            mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                            cmd,
                        )
                        .await?
                    } else {
                        self.resume_wim_document::<EsaWertebestellungWorkflow>(
                            inbound,
                            msg,
                            &key,
                            mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                            cmd,
                            None,
                        )
                        .await?
                    };
                    // An ORDRSP 19011 answering a Bestellung is the moment the
                    // MSB's Angebot stops being an offer and becomes the price
                    // agreement — and it is the **only** price basis an ESA has
                    // for the INVOIC 31009 that follows (§35 MsbG leaves the
                    // Entgelt for a Zusatzleistung to be agreed per request;
                    // there is no published Preisblatt for a Kapitel-4.6
                    // Messprodukt). File it where `invoicd` looks.
                    if pid == mako_wim::esa_wertebestellung::BESTAETIGUNG_PID.as_u32()
                        && matches!(outcome, IngestOutcome::Dispatched { .. })
                        && adapters::order_mode(msg) != Some(mako_wim::esa::Abonnement::EndeAbo)
                    {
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
                    let Some((sender, receiver, location)) =
                        crate::orchestrator::market_reference::quotation_parties_location(msg)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "no_correlation_key",
                        });
                    };
                    let Some(document) = adapters::document_number(msg) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "no_correlation_key",
                        });
                    };
                    let cmd =
                        adapters::wim_preisanfrage_registry(received_at).dispatch(raw, &fv)?;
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
                    let offer = mako_wim::preisanfrage::quotes_response_pid(pid)
                        .expect("registered request PID");
                    let key = crate::orchestrator::market_reference::price_request_key(
                        Direction::Inbound,
                        offer.as_u32(),
                        sender,
                        receiver,
                        document,
                    );
                    self.spawn_or_resume_keyed::<WimPreisanfrageWorkflow>(
                        inbound,
                        &key,
                        "wim-preisanfrage",
                        cmd,
                        &fv,
                        deadlines.as_slice(),
                        &[location],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else if pid == 21033 {
                    let Some(refusal) =
                        crate::orchestrator::market_reference::quotation_refusal(msg)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "no_correlation_key",
                        });
                    };
                    let Some((request_pid, _)) =
                        mako_wim::preisanfrage::refused_request(refusal.tree)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "unknown_decision_tree",
                        });
                    };
                    let offer = mako_wim::preisanfrage::quotes_response_pid(request_pid)
                        .expect("known commercial request");
                    let key = crate::orchestrator::market_reference::price_request_key(
                        Direction::Outbound,
                        offer.as_u32(),
                        refusal.receiver,
                        refusal.sender,
                        refusal.request,
                    );
                    let command =
                        adapters::wim_preisanfrage_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_by_key::<WimPreisanfrageWorkflow>(
                        inbound,
                        &key,
                        "wim-preisanfrage",
                        command,
                    )
                    .await
                } else if mako_wim::preisanfrage::QUOTES_PIDS.contains(&pid) {
                    // QUOTES AHB 1.1a ch. 4.1/4.2/4.4/4.5, pp. 6, 16, 25 and 34.
                    let Some(reference) =
                        crate::orchestrator::market_reference::header_order_reference(msg, "AAV")
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "no_correlation_key",
                        });
                    };
                    let Some((sender, receiver, _)) =
                        crate::orchestrator::market_reference::quotation_parties_location(msg)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-preisanfrage",
                            reason: "no_correlation_key",
                        });
                    };
                    let key = crate::orchestrator::market_reference::price_request_key(
                        Direction::Outbound,
                        pid,
                        receiver,
                        sender,
                        reference,
                    );
                    let cmd =
                        adapters::wim_preisanfrage_registry(received_at).dispatch(raw, &fv)?;
                    let next = if pid == 15004 {
                        let Some(document) = adapters::document_number(msg) else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "wim-preisanfrage",
                                reason: "no_correlation_key",
                            });
                        };
                        Some(
                            crate::orchestrator::market_reference::configuration_offer_key(
                                Direction::Inbound,
                                sender,
                                receiver,
                                document,
                            ),
                        )
                    } else {
                        None
                    };
                    self.resume_by_key_indexing::<WimPreisanfrageWorkflow>(
                        inbound,
                        &key,
                        "wim-preisanfrage",
                        cmd,
                        &[],
                        next.as_deref().as_slice(),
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
            "wim-rechnungsabwicklung" => {
                if matches!(pid, 17005 | 21032) {
                    self.billing_offer_decision(inbound, msg, pid).await
                } else if pid == 17006 {
                    let cmd = adapters::wim_rechnungsabwicklung_registry(inbound.received_at)
                        .dispatch(raw, &fv)?;
                    use crate::orchestrator::market_reference::{
                        quotation_parties_location, received_billing_end_key,
                    };
                    let Some(((issuer, respondent, location), document)) =
                        quotation_parties_location(msg)
                            .zip(adapters::document_number(msg))
                            .filter(|((_, _, malo), number)| {
                                malo.parse::<rubo4e::identifiers::MaloId>().is_ok()
                                    && number.trim() == *number
                                    && adapters::order_mode(msg)
                                        == Some(mako_wim::esa::Abonnement::EndeAbo)
                            })
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME,
                            reason: "invalid_billing_end_order",
                        });
                    };
                    let key = received_billing_end_key(issuer, respondent, location, document);
                    let deadlines = [(
                        mako_wim::RECHNUNGSABWICKLUNG_DEADLINE_LABEL,
                        fristen::deadline_at_werktage(
                            received_at,
                            fristen::antwort::RECHNUNGSABWICKLUNG_WERKTAGE,
                            HolidayCalendar::BdewMaKo,
                        ),
                    )];
                    self.spawn_or_resume_keyed::<mako_wim::WimRechnungsabwicklungWorkflow>(
                        inbound,
                        &key,
                        "wim-rechnungsabwicklung",
                        cmd,
                        &fv,
                        &deadlines,
                        &[location],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else if mako_wim::RECHNUNGSABWICKLUNG_ORDRSP_PIDS.contains(&pid) {
                    let workflow = mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME;
                    let Some(key) = billing_end_reply_key(msg, pid) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: workflow,
                            reason: "invalid_billing_end_reply",
                        });
                    };
                    let cmd = adapters::wim_rechnungsabwicklung_registry(inbound.received_at)
                        .dispatch(raw, &fv)?;
                    self.resume_wim_document::<mako_wim::WimRechnungsabwicklungWorkflow>(
                        inbound, msg, &key, workflow, cmd, None,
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
            // process under both parties and the Dokumentennummer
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
                    let mako_wim::technik_aenderung::TechnikAenderungCommand::ReceiveAuftrag {
                        sender,
                        kopf,
                        location_id,
                        ..
                    } = &cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected a 17011 order".into(),
                        ));
                    };
                    if sender.as_str().trim().is_empty()
                        || kopf.empfaenger.trim().is_empty()
                        || kopf.dokumentennummer.trim().is_empty()
                    {
                        return Err(EngineError::Deserialization(
                            "17011 requires both parties and the BGM document number".into(),
                        ));
                    }
                    let key = mako_wim::technik_aenderung::auftrag_key(
                        sender.as_str(),
                        &kopf.empfaenger,
                        &kopf.dokumentennummer,
                    );
                    let lokation = location_id.clone();
                    let extra: Vec<&str> = lokation.as_deref().into_iter().collect();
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
                    // its BGM DE 1004 in SG1 RFF+ON. ORDRSP AHB 1.1b ch. 4.12,
                    // p. 52 distinguishes the Z12 request [513] from Z93 [543].
                    let direct = matches!(msg, AnyMessage::Ordrsp(response) if response.bgm().is_some_and(|b| b.document_code == "Z12"));
                    let reference =
                        crate::orchestrator::market_reference::header_order_reference(msg, "ON");
                    let (Some((msb, issuer)), Some(role @ ("NB" | "LF")), Some(document), true) = (
                        adapters::message_parties(msg),
                        self.rolle_des_empfaengers(msg),
                        reference,
                        direct,
                    ) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-technik-aenderung",
                            reason: "unaddressed_technology_order",
                        });
                    };
                    let tree = if role == "NB" {
                        mako_pruefung::codes::EBD_MESSLOKATIONSAENDERUNG_NB
                    } else {
                        mako_pruefung::codes::EBD_MESSLOKATIONSAENDERUNG_LF
                    };
                    let decision = order_answer_adjustment(msg)
                        .filter(|(_, table)| *table == tree)
                        .and_then(|(code, _)| mako_pruefung::codes::lookup(tree, code))
                        .and_then(mako_pruefung::codes::AntwortCode::ist_zustimmung);
                    if decision != Some(pid == mako_wim::technik_aenderung::BESTAETIGUNG_PID) {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "wim-technik-aenderung",
                            reason: "mismatched_order_decision",
                        });
                    }
                    let original = crate::orchestrator::market_reference::order(
                        Direction::Outbound,
                        (issuer, role),
                        (msb, "MSB"),
                        document,
                        17_011,
                    );
                    let cmd = adapters::wim_technik_aenderung_registry().dispatch(raw, &fv)?;
                    self.resume_by_key::<WimTechnikAenderungWorkflow>(
                        inbound,
                        &original.key(""),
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
                    let mako_wim::WeiterverpflichtungCommand::ReceiveAuftrag {
                        melo_id,
                        nb,
                        msba,
                        dokumentennummer,
                        ..
                    } = &cmd
                    else {
                        unreachable!("the adapter builds ReceiveAuftrag");
                    };
                    let reference = crate::orchestrator::market_reference::continuation_order(
                        nb.as_str(),
                        msba.as_str(),
                        dokumentennummer,
                    );
                    if !reference.is_valid()
                        || self.mp_id_registry.as_ref().is_some_and(|r| {
                            let addresses_msba = ["MSB", "AMSB"].into_iter().any(|role| {
                                adapters::continuation_responder(r, role, msba.as_str())
                            });
                            !addresses_msba
                                || r.ahb_rolle(nb.as_str()).is_some_and(|role| role != "NB")
                        })
                    {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_wim::weiterverpflichtung::WORKFLOW_NAME,
                            reason: "unaddressed_continuation_order",
                        });
                    }
                    let location = melo_id.as_str().to_owned();
                    let _guard = self.key_locks.acquire(&location).await;
                    self.spawn_or_resume_keyed::<WimWeiterverpflichtungWorkflow>(
                        inbound,
                        &reference.key(""),
                        mako_wim::weiterverpflichtung::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[(
                            mako_wim::WEITERVERPFLICHTUNG_ANTWORT_WINDOW_LABEL,
                            antwort_due_at(pid, received_at),
                        )],
                        &[&location],
                        Some(occupied_by_own_reference),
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
                    ersteinbau::SCHEITERN_PID => {
                        let name = ersteinbau::WORKFLOW_NAME;
                        if role != Some("MSB") {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "unsupported_ersteinbau_recipient",
                            });
                        }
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
                        let mut ids = self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &key)
                            .await?;
                        ids.retain(|id| id.workflow_id.name.as_ref() == ersteinbau::WORKFLOW_NAME);
                        let [identity] = ids.as_slice() else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: ersteinbau::WORKFLOW_NAME,
                                reason: if ids.is_empty() {
                                    "process_not_found"
                                } else {
                                    "ambiguous_announcement"
                                },
                            });
                        };
                        let cmd = adapters::wim_ersteinbau_registry("MSB")
                            .dispatch(msg, &identity.workflow_id.format_version)?;
                        self.resume_identity::<WimErsteinbauWorkflow>(
                            inbound,
                            ersteinbau::WORKFLOW_NAME,
                            identity.clone(),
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

fn billing_end_reply_key(msg: &AnyMessage, pid: u32) -> Option<String> {
    use crate::orchestrator::market_reference::{billing_end_key, header_order_reference};
    let AnyMessage::Ordrsp(reply) = msg else {
        return None;
    };
    let (respondent, issuer) = adapters::message_parties(msg)?;
    if reply.bgm()?.document_code != "Z29"
        || adapters::order_mode(msg)? != mako_wim::esa::Abonnement::EndeAbo
    {
        return None;
    }
    let mut dates = reply.dtm().iter().filter(|d| d.qualifier == "203");
    let date = dates.next()?;
    if date.format.as_deref() != Some("303") || dates.next().is_some() {
        return None;
    }
    let day = adapters::prozesstag(Some(date), mako_fristen::Sparte::Strom).ok()??;
    let document = header_order_reference(msg, "ON")?;
    let mut reasons = msg.segments().iter().filter(|s| s.tag == "AJT");
    let reason = reasons.next()?;
    if reasons.next().is_some() {
        return None;
    }
    let tree = reason.component_str(1, 0)?;
    let code = mako_pruefung::codes::lookup(tree, reason.component_str(0, 0)?)?;
    (code.ist_zustimmung() == Some(pid == 19009))
        .then(|| billing_end_key(issuer, respondent, document, &day, tree))
}
