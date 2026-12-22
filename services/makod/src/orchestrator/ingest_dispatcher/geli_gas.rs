//! GeLi Gas ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery, extraction helpers, and the consent gate live in `super`.

use super::*;

impl EdifactIngestDispatcher {
    /// A Strom MSB can receive a Gas rejection (ORDERS AHB 1.1b, ch. 4.1.1.2, pp. 10–11).
    pub(super) async fn gda_reply_owners(
        &self,
        msg: &AnyMessage,
    ) -> Result<Vec<ProcessIdentity>, EngineError> {
        let registry = self.store.as_process_registry();
        let mut owners = Vec::new();
        for (key, workflow) in [
            (adapters::gda_process_key(msg), mako_gpke::GDA_WORKFLOW_NAME),
            (
                adapters::gda_gas_process_key(msg),
                mako_geli_gas::geschaeftsdatenanfrage::WORKFLOW_NAME,
            ),
        ] {
            if !key.is_empty() {
                owners.extend(
                    registry
                        .lookup_correlated(self.tenant_id, &key)
                        .await?
                        .into_iter()
                        .filter(|id| id.workflow_id.name.as_ref() == workflow),
                );
            }
        }
        Ok(owners)
    }

    /// Phase-2 dispatch arms for the GeLi Gas workflow family:
    /// `geli-gas-sperrung-msb`
    /// `geli-gas-sperrung-nb`
    /// `geli-gas-sperrung-lf`
    /// `geli-gas-supplier-change`
    /// `geli-gas-mscons`
    /// `geli-gas-stornierung`
    /// `geli-gas-sperrprozesse-invoic`
    /// `geli-gas-partin`
    /// `geli-gas-lf-anmeldung`
    /// `geli-gas-datenabruf`
    pub(super) async fn dispatch_geli_gas(
        &self,
        msg: &AnyMessage,
        workflow_name: &str,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        let received_at = inbound.received_at;
        let fv = detect_format_version(msg);
        let raw: &(dyn Any + Sync) = msg;

        match workflow_name {
            // ── Sperrung Gas — gMSB side (ORDERS 17116) ──────────────────────
            // The GNB's Anfrage Sperrung. The gMSB's Frist is set by the BDEW
            // AWH Sperrprozesse Gas, which is not mirrored, so no window opens;
            // its own workflow name keeps a combined GNB/gMSB from resuming its
            // own Sperrauftrag on the same MaLo.
            "geli-gas-sperrung-msb" => {
                match pid {
                    mako_geli_gas::sperrung_msb::ANFRAGE_PID => {
                        let cmd = adapters::geli_gas_sperrung_msb_registry().dispatch(raw, &fv)?;
                        let mako_geli_gas::sperrung_msb::SperrungMsbGasCommand::ReceiveAnfrage {
                            anfrage,
                            ..
                        } = &cmd
                        else {
                            return Err(EngineError::Deserialization(
                                "expected an inbound 17116".into(),
                            ));
                        };
                        let reference = crate::orchestrator::market_reference::blocking_order(
                            anfrage.netzbetreiber.as_str(),
                            anfrage.msb.as_str(),
                            &anfrage.dokumentennummer,
                        );
                        if !reference.is_valid() || anfrage.malo.as_str().is_empty() {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "geli-gas-sperrung-msb",
                                reason: "no_correlation_key",
                            });
                        }
                        let location = anfrage.malo.as_str().to_owned();
                        let _guard = self.key_locks.acquire(&location).await;
                        self.spawn_or_resume_keyed::<mako_geli_gas::sperrung_msb::GeliGasSperrungMsbWorkflow>(
                        inbound, &reference.key(""), "geli-gas-sperrung-msb", cmd, &fv, &[], &[&location], Some(occupied_by_own_reference),
                    )
                    .await
                    }
                    39001 => {
                        let key = received_suspension_key(msg, pid).unwrap_or_default();
                        let cmd = mako_geli_gas::sperrung_msb::SperrungMsbGasCommand::ReceiveCancellation {
                        message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                    };
                        self.resume_by_key::<mako_geli_gas::sperrung_msb::GeliGasSperrungMsbWorkflow>(inbound, &key, "geli-gas-sperrung-msb", cmd).await
                    }
                    _ => Ok(IngestOutcome::Skipped {
                        workflow_name: "geli-gas-sperrung-msb",
                        reason: "pid_not_in_dispatch_table",
                    }),
                }
            }
            // ── GeLi Gas Sperrung — NB side ───────────────────────────────────
            // PIDs 17115/17117: Gas-Sperrauftrag (LFG → GNB) — spawn.
            "geli-gas-sperrung-nb" => match pid {
                17115 | 17117 => {
                    let cmd = adapters::geli_gas_sperrung_nb_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // The GNB's answer: „spätester ÜT ist der 1. WT nach dem ÜT
                    // von Nr. 1". GeLi Gas 3.0 holds no Sperrprozess, so the
                    // Sparte-neutral 17115 / 17117 rows of
                    // `mako_fristen::antwort` (GPKE Teil 2 Kap. 3.5.1.2 /
                    // 3.5.2.2 Nr. 2) are the window — the one the LF side
                    // registers for the same Auftrag.
                    let due_at = antwort_due_at(pid, received_at);
                    let key = received_suspension_key(msg, pid).unwrap_or_default();
                    let _guard = self.key_locks.acquire(malo_id.as_str()).await;
                    self.spawn_or_resume_keyed::<GeliGasSperrungNbWorkflow>(
                        inbound,
                        &key,
                        "geli-gas-sperrung-nb",
                        cmd,
                        &fv,
                        &[(
                            mako_geli_gas::GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL,
                            due_at,
                        )],
                        &[malo_id.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                // ORDRSP 19118/19119: the gMSB's Bestätigung/Ablehnung of the
                // Anfrage Sperrung the GNB forwarded.
                19118 | 19119 => {
                    let cmd =
                        adapters::geli_gas_sperrung_nb_response_registry().dispatch(raw, &fv)?;
                    let key = blocking_order_reply_key(msg, pid, mako_engine::types::Sparte::Gas);
                    self.resume_by_key::<GeliGasSperrungNbWorkflow>(
                        inbound,
                        &key,
                        "geli-gas-sperrung-nb",
                        cmd,
                    )
                    .await
                }
                39000 => {
                    let cmd =
                        adapters::geli_gas_sperrung_nb_stornierung_registry().dispatch(raw, &fv)?;
                    let order_ref = received_suspension_key(msg, pid).unwrap_or_default();
                    self.resume_by_key::<GeliGasSperrungNbWorkflow>(
                        inbound,
                        &order_ref,
                        "geli-gas-sperrung-nb",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-sperrung-nb",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GeLi Gas Sperrung — LF side ───────────────────────────────────
            // PIDs 19116/19117: Gas-Bestätigung/Ablehnung (GNB → LFG) — resume.
            "geli-gas-sperrung-lf" => match pid {
                // 19116/19117 answer the Gas-Sperrauftrag (ORDERS 17115);
                // 19128/19129 answer the Stornierung (ORDCHG 39000).
                19116 | 19117 | 19128 | 19129 => {
                    let cmd = adapters::geli_gas_sperrung_lf_registry().dispatch(raw, &fv)?;
                    let key =
                        supplier_suspension_ordrsp_key(msg, pid, mako_engine::types::Sparte::Gas)
                            .unwrap_or_default();
                    self.resume_by_key::<GeliGasSperrungLfWorkflow>(
                        inbound,
                        &key,
                        "geli-gas-sperrung-lf",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-sperrung-lf",
                    reason: "pid_not_in_resume_table",
                }),
            },
            // ── GeLi Gas SupplierChange ──────────────────────────────────────
            // 44008/44009, 44011/44012, 44014/44015: the LF's answer to an
            // Anfrage this GNB sent (44007, 44010, 44013) — resume the GNB's
            // own process under `gnb_anfrage_key`, the key `geli.eog.anmelden`
            // spawned it under. Never the bare MaLo: on a combined NB+LF
            // deployment the LF's process answering the same Anfrage runs
            // there. Never a spawn: an answer with no Anfrage behind it has
            // nothing to answer. Routed only on an NB deployment
            // (`GeliGasModule::register_pids_with_roles`).
            "geli-gas-supplier-change" if mako_geli_gas::GNB_ANTWORT_PIDS.contains(&pid) => {
                let cmd =
                    adapters::geli_gas_gnb_antwort_registry(received_at).dispatch(raw, &fv)?;
                // UTILMD Gas AHB 1.2 ch. 5.4, 5.7 and 5.9, pp. 38, 69 and 77.
                let key = match pid {
                    44_008 | 44_009 => decommission_reply(msg, pid),
                    44_014 | 44_015 => gas_reply_key(msg, 44_013),
                    44_011 | 44_012 => (|| {
                        let AnyMessage::Utilmd(u) = msg else {
                            return None;
                        };
                        let (lfa, gnb) = adapters::message_parties(msg)?;
                        let original = adapters::original_utilmd_transaction(u)?;
                        let malo = extract_malo_from_msg(msg);
                        (!malo.as_str().is_empty() && u.bgm()?.document_code == "E02").then(|| {
                            mako_geli_gas::lieferbeginn::abmeldungsantwort_key(
                                malo.as_str(),
                                gnb,
                                lfa,
                                original,
                            )
                        })
                    })(),
                    _ => None,
                }
                .unwrap_or_default();
                let name = "geli-gas-supplier-change";
                let receipt = match self.market_document_receipt(msg, name).await? {
                    Ok(receipt) => receipt,
                    Err(outcome) => return Ok(outcome),
                };
                self.resume_by_key_indexing::<GeliGasSupplierChangeWorkflow>(
                    inbound,
                    &key,
                    name,
                    cmd,
                    &[],
                    &[&receipt.address, &receipt.contents],
                )
                .await
            }
            // UTILMD Gas AHB 1.2 ch. 5.1 p. 18 [81]: a changed list member names the issued 44019 IDE.
            "geli-gas-supplier-change" if pid == 44020 => {
                let name = "geli-gas-supplier-change";
                let unproven = IngestOutcome::Skipped {
                    workflow_name: name,
                    reason: "missing_market_reference",
                };
                let AnyMessage::Utilmd(u) = msg else {
                    return Ok(unproven);
                };
                let [tx] = u.transactions() else {
                    return Ok(unproven);
                };
                let mut deviations = u
                    .segments()
                    .iter()
                    .skip_while(|s| s.tag != "IDE")
                    .skip(1)
                    .take_while(|s| {
                        !matches!(s.tag.as_ref(), "LOC" | "RFF" | "SEQ" | "NAD" | "UNT")
                    })
                    .filter(|s| s.tag == "FTX" && s.component_str(0, 0) == Some("ABO"));
                if tx.ide.qualifier != "24"
                    || tx.ftx.iter().filter(|f| f.qualifier == "ABO").count() != 1
                    || deviations.next().and_then(|s| s.component_str(2, 0)) != Some("Z03")
                    || deviations.next().is_some()
                    || u.segments()
                        .iter()
                        .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("TN"))
                    || u.bgm().is_none_or(|b| b.document_code != "E03")
                {
                    return Ok(unproven);
                }
                let Some(((sender, peer), transaction)) = adapters::message_parties(msg)
                    .zip(tx.vorgangsnummer().filter(|v| !v.is_empty()))
                else {
                    return Ok(unproven);
                };
                let key = crate::orchestrator::market_reference::incoming_gas_transaction(
                    sender,
                    peer,
                    "E03",
                    transaction,
                );
                let cmd = adapters::geli_gas_registry(received_at).dispatch(raw, &fv)?;
                let receipt = match self.market_document_receipt(msg, name).await? {
                    Ok(receipt) => receipt,
                    Err(outcome) => return Ok(outcome),
                };
                let malo = extract_malo_from_msg(msg);
                self.spawn_or_resume_keyed::<GeliGasSupplierChangeWorkflow>(
                    inbound,
                    &key,
                    name,
                    cmd,
                    &fv,
                    &[(
                        mako_geli_gas::LIEFERBEGINN_RESPONSE_WINDOW_LABEL,
                        antwort_due_at(pid, received_at),
                    )],
                    &[malo.as_str(), &receipt.address, &receipt.contents],
                    Some(occupied_by_own_reference),
                )
                .await
            }
            // One MaLo can have multiple confirmed future applications. Each 44001
            // owns its addressed transaction key; the MaLo also indexes it for operators.
            "geli-gas-supplier-change" => match pid {
                44001..=44021 => {
                    let cmd = adapters::geli_gas_registry(received_at).dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Business answer Frist, per PID, from the GeLi Gas 3.0
                    // table in `mako_geli_gas::antwortfrist` — Ablauf des
                    // 4. WT for an Anmeldung (44001), des 3. WT for an
                    // Abmeldung (44004), des 2. WT for the EoG Zuordnung
                    // (44013). The often-quoted 10 Werktage is the *supplier's*
                    // Vorlauffrist for a Lieferantenwechsel, not the GNB's
                    // answer window; using it left a Gas Anmeldung looking
                    // healthy six Werktage past its Frist.
                    //
                    // A PID the Festlegung does not quantify — the Bestandsliste
                    // 44019 and its Änderungsmeldung 44020 have their Frist set
                    // per Netzbetreiber under Kap. 2.6 — falls through to the
                    // operating convention in `antwort_due_at`, which logs that
                    // it is not a regulatory Frist. It must not fall back to
                    // 10 Werktage: that would give an unquantified process a
                    // longer window than any quantified one in the family.
                    let received = received_at;
                    let due_at = antwort_due_at(pid, received);
                    let key = if pid == 44_010 {
                        mako_geli_gas::lieferbeginn::lfa_anfrage_key(malo_id.as_str())
                    } else {
                        malo_id.as_str().to_owned()
                    };
                    let original_key = (|| {
                        let category = mako_geli_gas::lf_anmeldung::request_category(pid)?;
                        let AnyMessage::Utilmd(u) = msg else {
                            return None;
                        };
                        let [tx] = u.transactions() else { return None };
                        let (sender, receiver) = adapters::message_parties(msg)?;
                        let transaction = tx.vorgangsnummer()?.trim();
                        (tx.ide.qualifier == "24"
                            && !transaction.is_empty()
                            && u.bgm()?.document_code == category)
                            .then(|| {
                                crate::orchestrator::market_reference::incoming_gas_transaction(
                                    sender,
                                    receiver,
                                    category,
                                    transaction,
                                )
                            })
                    })();
                    let deadlines = [(mako_geli_gas::LIEFERBEGINN_RESPONSE_WINDOW_LABEL, due_at)];
                    if pid == 44_001 {
                        let Some(reference) = original_key.as_deref() else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "geli-gas-supplier-change",
                                reason: "missing_market_reference",
                            });
                        };
                        return self
                            .spawn_or_resume_keyed::<GeliGasSupplierChangeWorkflow>(
                                inbound,
                                reference,
                                mako_geli_gas::WORKFLOW_NAME,
                                cmd,
                                &fv,
                                &deadlines,
                                &[malo_id.as_str()],
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    let extra: Vec<_> = original_key.as_deref().into_iter().collect();
                    self.spawn_or_resume_keyed::<GeliGasSupplierChangeWorkflow>(
                        inbound,
                        &key,
                        mako_geli_gas::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &deadlines,
                        &extra,
                        Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-supplier-change",
                    reason: "pid_not_in_spawn_table",
                }),
            },
            // ── GeLi Gas Informationsmeldungen (44036–44038) ─────────────────
            // NB → LFN/LFA/LFZ, AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 2 / 6 / 7.
            //
            // **No deadline at all.** There is no Antwortnachricht to be late
            // with, and a Gas APERAK reports a Verarbeitbarkeitsfehler only,
            // which the workflow enqueues itself — the APERAK window
            // `dispatch` derives opens beside it. The Frist these carry
            // belongs to the *sending* GNB.
            "geli-gas-zuordnungsmeldung" => {
                if mako_geli_gas::GAS_ZUORDNUNGSMELDUNG_PIDS.contains(&pid) {
                    let cmd = adapters::geli_gas_zuordnungsmeldung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // See the Strom twin: an always-`false` occupancy verdict,
                    // because three Meldungen ride one MaLo per Lieferbeginn.
                    self.spawn_or_resume_guarded::<mako_geli_gas::GeliGasZuordnungsmeldungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "geli-gas-zuordnungsmeldung",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "geli-gas-zuordnungsmeldung",
                        reason: "pid_not_in_spawn_table",
                    })
                }
            }
            // ── GeLi Gas Stammdatenänderung (44109–44182) ─────────────────────
            // Änderung PIDs spawn a Berechtigter process; Antwort PIDs resume a
            // change we initiated. The workflow registers the 10-WT Antwort
            // deadline. An Anfrage zur Stammdatenänderung (G8–G10) spawns
            // the Verantwortlicher's `ReceiveAnfrage` process, which waits for
            // `geli.stammdaten.anfrage.beantworten` inside the same window.
            "geli-gas-stammdatenaenderung" => {
                let malo_id = extract_malo_from_msg(msg);
                let name = mako_geli_gas::stammdatenaenderung::WORKFLOW_NAME;
                if mako_geli_gas::stammdatenaenderung::is_anfrage_response_pid(pid)
                    || (mako_geli_gas::stammdatenaenderung::is_antwort_pid(pid)
                        && !mako_geli_gas::stammdatenaenderung::is_aenderung_pid(pid))
                {
                    let cmd =
                        adapters::geli_gas_stammdaten_registry(received_at).dispatch(raw, &fv)?;
                    let key = gas_reply_key(msg, pid).unwrap_or_default();
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.resume_by_key_indexing::<mako_geli_gas::GeliGasStammdatenaenderungWorkflow>(
                        inbound, &key, name, cmd, &[], &[&receipt.address, &receipt.contents],
                    ).await
                } else {
                    let cmd =
                        adapters::geli_gas_stammdaten_registry(received_at).dispatch(raw, &fv)?;
                    let key = match &cmd {
                        mako_geli_gas::GasStammdatenCommand::ReceiveAnfrage {
                            sender,
                            receiver,
                            vorgangsnummer: Some(reference),
                            ..
                        }
                        | mako_geli_gas::GasStammdatenCommand::ReceiveAenderung {
                            sender,
                            receiver,
                            vorgangsnummer: Some(reference),
                            ..
                        } if !reference.is_empty()
                            && matches!(msg, AnyMessage::Utilmd(u) if u.transactions().len() == 1 && u.transactions()[0].ide.qualifier == "24" && u.bgm().is_some_and(|b| b.document_code == "E03")) =>
                        {
                            crate::orchestrator::market_reference::incoming_gas_transaction(
                                sender.as_str(),
                                receiver.as_str(),
                                "E03",
                                reference,
                            )
                        }
                        _ => {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "no_correlation_key",
                            });
                        }
                    };
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.spawn_or_resume_keyed::<mako_geli_gas::GeliGasStammdatenaenderungWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &fv,
                        &[],
                        &[malo_id.as_str(), &receipt.address, &receipt.contents],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
            }
            // ── GeLi Gas MSCONS data delivery ─────────────────────────────────
            // PIDs 13002, 13007–13009: MSCONS Gas Messdaten (NB/MSB → LFG) — spawn.
            "geli-gas-mscons" => match pid {
                19102 => {
                    let name = mako_geli_gas::mscons::WORKFLOW_NAME;
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    let Some((((issuer, recipient), doc), original)) =
                        adapters::message_parties(msg)
                            .zip(adapters::document_number(msg))
                            .zip(
                                crate::orchestrator::market_reference::header_order_reference(
                                    msg, "ON",
                                ),
                            )
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: name,
                            reason: "no_correlation_key",
                        });
                    };
                    let key = mako_service::market_reference::document_key(
                        17102, recipient, issuer, original,
                    );
                    let command = mako_geli_gas::mscons::GasMsconsDatenCommand::Refuse {
                        original: original.into(),
                        issuer: issuer.into(),
                        recipient: recipient.into(),
                        document: doc.into(),
                    };
                    self.resume_by_key_indexing::<GeliGasMsconsWorkflow>(
                        inbound,
                        &key,
                        name,
                        command,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                }
                13002 | 13007 | 13008 | 13009 => {
                    self.receive_gas_values(inbound, msg, pid, &fv).await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-mscons",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // The GNB or Altlieferant decides 44022 on the addressed original.
            "geli-gas-stornierung" => {
                match pid {
                    44022 => {
                        let request = adapters::incoming_gas_withdrawal(msg).ok_or_else(|| {
                            EngineError::Deserialization(
                                "44022 requires one addressed IDE+24, BGM, STS+7 E05 and SG6 RFF+ACW".into(),
                            )
                        })?;
                        let key = crate::orchestrator::market_reference::incoming_gas_transaction(
                            request.sender.as_str(),
                            request.receiver.as_str(),
                            &request.category,
                            &request.original,
                        );
                        let case_key =
                            crate::orchestrator::market_reference::incoming_gas_withdrawal(
                                request.sender.as_str(),
                                request.receiver.as_str(),
                                &request.document.transaction,
                            );
                        let cmd = adapters::geli_gas_stornierung_registry().dispatch(raw, &fv)?;
                        let _case_guard = self
                            .key_locks
                            .acquire(&format!("/gas-withdrawal/{case_key}"))
                            .await;
                        let matching = self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &key)
                            .await?;
                        let cases = self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &case_key)
                            .await?;
                        let conflict = match (cases.as_slice(), matching.as_slice()) {
                            ([], _) => false,
                            ([case], []) => {
                                case.workflow_id.name.as_ref()
                                    != mako_geli_gas::STORNIERUNG_WORKFLOW_NAME
                            }
                            ([case], [original]) => case.process_id != original.process_id,
                            _ => true,
                        };
                        if conflict {
                            return Err(EngineError::Deserialization(
                                "the Gas withdrawal IDE is already bound to another original"
                                    .into(),
                            ));
                        }
                        if matching.is_empty() && !cases.is_empty() {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
                                reason: "withdrawal_already_recorded",
                            });
                        }
                        if !matching.is_empty()
                            && matches!(
                                &cmd,
                                mako_geli_gas::GeliGasStornierungCommand::ReceiveUtilmd {
                                    validation_passed: true,
                                    ..
                                }
                            )
                        {
                            return self
                                .resume_by_key_indexing::<GeliGasSupplierChangeWorkflow>(
                                    inbound,
                                    &key,
                                    mako_geli_gas::lieferbeginn::WORKFLOW_NAME,
                                    mako_geli_gas::GasSupplierChangeCommand::ReceiveWithdrawal {
                                        request,
                                        message_ref: mako_engine::types::MessageRef::new(
                                            msg.message_ref(),
                                        ),
                                    },
                                    &[],
                                    &[case_key.as_str()],
                                )
                                .await;
                        }
                        // No Festlegung quantifies the answer to a Stornierung
                        // (GeLi Gas 3.0 Kap. 2.7, AWH GeLi Gas V1.2 Kap. 1.8), so
                        // `mako_fristen::antwort` has no row and the window is the
                        // operating convention `antwort_due_at` logs as such.
                        let due_at = antwort_due_at(pid, received_at);
                        self.spawn_or_resume_guarded::<GeliGasStornierungWorkflow>(
                            inbound,
                            &case_key,
                            "geli-gas-stornierung",
                            cmd,
                            &fv,
                            &[(mako_geli_gas::STORNIERUNG_RESPONSE_WINDOW_LABEL, due_at)],
                            mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                        )
                        .await
                    }
                    _ => Ok(IngestOutcome::Skipped {
                        workflow_name: "geli-gas-stornierung",
                        reason: "pid_not_in_dispatch_table",
                    }),
                }
            }
            // ── GeLi Gas Sperrprozesse INVOIC — PID 31011 ────────────────────
            // PID 31011: Rechnung sonstige Leistung AWH (GNB → LFG) — spawn.
            "geli-gas-sperrprozesse-invoic" => match pid {
                31011 => {
                    let cmd =
                        adapters::geli_gas_sperrprozesse_invoic_registry().dispatch(raw, &fv)?;
                    let (key, document_lookup) = inbound_invoice_keys(msg);
                    // The Zahlungsziel the invoice states (`SG8 DTM+265`, Muss
                    // on 31011 — INVOIC AHB 1.0b Kap. 3.1.5).
                    let due_at = zahlungsziel_due(msg, pid)?;
                    self.spawn_or_resume_keyed::<GeliGasSperrprozesseInvoicWorkflow>(
                        inbound,
                        &key,
                        "geli-gas-sperrprozesse-invoic",
                        cmd,
                        &fv,
                        &[(mako_geli_gas::SPERRPROZESSE_INVOIC_SETTLEMENT_LABEL, due_at)],
                        &[&document_lookup],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                29001 => {
                    let cmd = adapters::geli_gas_correctness_registry().dispatch(raw, &fv)?;
                    self.resume_by_key::<GeliGasSperrprozesseInvoicWorkflow>(
                        inbound,
                        &invoice_reply_key(msg),
                        "geli-gas-sperrprozesse-invoic",
                        cmd,
                    )
                    .await
                }
                33001..=33004 => {
                    let cmd = adapters::geli_gas_payment_registry().dispatch(raw, &fv)?;
                    self.resume_by_key::<GeliGasSperrprozesseInvoicWorkflow>(
                        inbound,
                        &invoice_reply_key(msg),
                        "geli-gas-sperrprozesse-invoic",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-sperrprozesse-invoic",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GeLi Gas PARTIN Kommunikationsdaten (PIDs 37008–37014) ────────
            "geli-gas-partin" => {
                if mako_geli_gas::partin::PARTIN_GAS_PIDS.contains(&pid) {
                    let cmd = adapters::geli_gas_partin_registry().dispatch(raw, &fv)?;
                    // Kommunikationsdaten describe the sending Marktpartner.
                    let malo_id = extract_sender_key(msg);
                    self.spawn_or_resume_guarded::<GeliGasPartinWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "geli-gas-partin",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "geli-gas-partin",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // The six supply-change answers and the two cancellation answers belong to the
            // original request. A confirmed withdrawal closes its answer duty in the same append.
            "geli-gas-lf-anmeldung" => match pid {
                p if mako_geli_gas::lf_anmeldung::ANTWORT_PIDS_LF.contains(&p)
                    || mako_geli_gas::STORNIERUNG_ANTWORT_PIDS_LF.contains(&p) =>
                {
                    let original =
                        mako_geli_gas::lf_anmeldung::request_for_answer(pid).unwrap_or(44_022);
                    let Some(key) = gas_reply_key(msg, original) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                            reason: "missing_market_reference",
                        });
                    };
                    let cmd = adapters::geli_gas_lf_anmeldung_registry().dispatch(raw, &fv)?;
                    let name = mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME;
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.resume_by_key_indexing::<GeliGasLfAnmeldungWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-lf-anmeldung",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── Registered in the PidRouter, no typed dispatch arm ─────────
            //
            // The PIDs below route to a workflow their domain module registers,
            // but no adapter turns the message into a command. They are answered
            // "not yet dispatched" so the arm is explicit rather than falling
            // through to the catch-all warn.
            //
            // Adding one: an `AdapterRegistry<WorkflowType>` in adapters.rs plus
            // a `spawn_or_resume` arm above.
            // ── GeLi Gas Datenabruf (PIDs 17103/17104 inbound, 19103/19104 ORDRSP) ─
            // 17103: the GNB receives the LF's Anfrage Brennwert / Zustandszahl;
            // 17104: the NB Strom receives the MSB Gas's Anfrage — spawn.
            // 19103/19104: LF receives ORDRSP rejection from NB — resume.
            // ERP-initiated outbound (LF sends 17103) uses geli.datenabruf.anfragen command.
            // ── Geschäftsdatenanfrage Gas (BK7-24-01-009 Anlage Kap. 4.4) ──
            // The Gas NB opens the ORDERS. Replies reverse its NAD parties
            // and quote its BGM number in RFF+AAV or RFF+ON.
            "geli-gas-geschaeftsdatenanfrage" => {
                use mako_geli_gas::geschaeftsdatenanfrage as gda;
                let cmd =
                    adapters::geli_gas_geschaeftsdatenanfrage_registry().dispatch(raw, &fv)?;
                let key = adapters::gda_gas_process_key(msg);
                if gda::ANFRAGE_PIDS.contains(&pid) {
                    let due_at = antwort_due_at(pid, received_at);
                    self.spawn_or_resume_guarded::<gda::GeliGasGeschaeftsdatenanfrageWorkflow>(
                        inbound,
                        &key,
                        gda::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &[(gda::ANTWORT_WINDOW_LABEL, due_at)],
                        occupied_by_own_reference,
                    )
                    .await
                } else {
                    self.resume_by_key::<gda::GeliGasGeschaeftsdatenanfrageWorkflow>(
                        inbound,
                        &key,
                        gda::WORKFLOW_NAME,
                        cmd,
                    )
                    .await
                }
            }
            "geli-gas-datenabruf" => match pid {
                17103 | 17104 => {
                    let name = mako_geli_gas::GELI_GAS_DATENABRUF_WORKFLOW_NAME;
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    let cmd =
                        adapters::geli_gas_datenabruf_receive_registry().dispatch(msg, &fv)?;
                    let location = extract_malo_from_msg(msg);
                    let mut keys = vec![receipt.contents.as_str()];
                    if !location.as_str().is_empty() {
                        keys.push(location.as_str());
                    }
                    let due = datenabruf_antwort_due(msg, pid, received_at)?;
                    self.spawn_or_resume_keyed::<GeliGasDatenabrufWorkflow>(
                        inbound,
                        &receipt.address,
                        name,
                        cmd,
                        &fv,
                        &[(mako_geli_gas::datenabruf::ANTWORT_WINDOW_LABEL, due)],
                        &keys,
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                // 55194 is the NB Strom's Stammdaten answering a 17104. It
                // resumes the Anfrage it names in `SG6 RFF+AAV` and never
                // spawns: an answer to no Anfrage has nothing to close.
                mako_geli_gas::datenabruf::GDA_ANTWORT_PID => {
                    let name = mako_geli_gas::datenabruf::WORKFLOW_NAME;
                    let missing = IngestOutcome::Skipped {
                        workflow_name: name,
                        reason: "no_correlation_key",
                    };
                    let AnyMessage::Utilmd(u) = msg else {
                        return Ok(missing);
                    };
                    let [tx] = u.transactions() else {
                        return Ok(missing);
                    };
                    let mut refs = tx.references.iter().filter(|r| r.qualifier == "AAV");
                    let Some(original) = refs
                        .next()
                        .and_then(|r| r.reference.as_deref())
                        .filter(|n| !n.trim().is_empty())
                    else {
                        return Ok(missing);
                    };
                    if tx.ide.qualifier != "24"
                        || tx.transaktionsgrund().is_none_or(|t| t.grund != "ZY5")
                        || tx
                            .ide
                            .object_id
                            .as_deref()
                            .is_none_or(|id| id.trim().is_empty())
                        || refs.next().is_some()
                        || u.segments()
                            .iter()
                            .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AAV"))
                            .count()
                            != 1
                        || u.bgm().is_none_or(|b| b.document_code != "E44")
                    {
                        return Ok(missing);
                    }
                    let Some(((issuer, recipient), doc)) =
                        adapters::message_parties(msg).zip(adapters::document_number(msg))
                    else {
                        return Ok(missing);
                    };
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    // Each ZF3 owns one Z19 (UTILMD AHB Strom 2.2 ch. 9.5 p. 651,
                    // MIG Strom S2.2 segment 00255 p. 290).
                    let mut points = Vec::new();
                    for group in tx
                        .sequences
                        .iter()
                        .filter(|g| g.seq.action.as_deref() == Some("ZF3"))
                    {
                        let mut refs = group.references.iter().filter(|r| r.qualifier == "Z19");
                        let Some(id) = refs.next().and_then(|r| r.reference.as_deref()) else {
                            return Ok(missing);
                        };
                        if refs.next().is_some() || rubo4e::identifiers::MeloId::new(id).is_err() {
                            return Ok(missing);
                        }
                        points.push(id.to_owned());
                    }
                    if points.is_empty() {
                        return Ok(missing);
                    }
                    let key = mako_service::market_reference::document_key(
                        17104, recipient, issuer, original,
                    );
                    let command = mako_geli_gas::GeliGasDatenabrufCommand::ReceiveMasterData {
                        original: original.into(),
                        document: doc.into(),
                        issuer: issuer.into(),
                        recipient: recipient.into(),
                        points,
                    };
                    self.resume_by_key_indexing::<GeliGasDatenabrufWorkflow>(
                        inbound,
                        &key,
                        name,
                        command,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                }
                19103 | 19104 => {
                    let Some(key) =
                        crate::orchestrator::market_reference::header_order_reference(msg, "ON")
                            .and_then(|n| {
                                crate::orchestrator::market_reference::answered_order_key(
                                    msg,
                                    if pid == 19103 { 17103 } else { 17104 },
                                    n,
                                )
                            })
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "geli-gas-datenabruf",
                            reason: "no_correlation_key",
                        });
                    };
                    let name = "geli-gas-datenabruf";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    let owners = self
                        .store
                        .as_process_registry()
                        .lookup_correlated(self.tenant_id, &key)
                        .await?;
                    if let Err(outcome) = response_identity(owners, name) {
                        return Ok(outcome);
                    }
                    let cmd =
                        adapters::geli_gas_datenabruf_ablehnung_registry().dispatch(raw, &fv)?;
                    self.resume_by_key_indexing::<GeliGasDatenabrufWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "geli-gas-datenabruf",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            wf_name => unknown_workflow_skip(wf_name, pid),
        }
    }
    /// MSCONS AHB 3.2 ch. 6.4.2 pp. 50–52 distinguishes an order from a metering correction.
    async fn receive_gas_values(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        pid: u32,
        fv: &FormatVersion,
    ) -> Result<IngestOutcome, EngineError> {
        use crate::orchestrator::market_reference::header_order_reference;
        use mako_geli_gas::mscons::GasMsconsDatenCommand;
        const NAME: &str = mako_geli_gas::mscons::WORKFLOW_NAME;
        let unmatched = IngestOutcome::Skipped {
            workflow_name: NAME,
            reason: "no_correlation_key",
        };
        let receipt = match self.market_document_receipt(msg, NAME).await? {
            Ok(r) => r,
            Err(outcome) => return Ok(outcome),
        };
        let Some(((sender, receiver), document)) =
            adapters::message_parties(msg).zip(adapters::document_number(msg))
        else {
            return Ok(unmatched);
        };
        let cmd = adapters::geli_gas_mscons_registry().dispatch(msg, fv)?;
        let GasMsconsDatenCommand::ReceiveMscons {
            ref reads,
            ref zaehlerstaende,
            ref location_id,
            validation_passed,
            ..
        } = cmd
        else {
            unreachable!("the MSCONS adapter returns received measurements");
        };
        let has_agi = msg
            .segments()
            .iter()
            .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AGI"));
        let quality = pid == 13009
            && reads.iter().any(|r| {
                matches!(
                    r.obis_code.as_deref(),
                    Some("7-0:52.0.22" | "7-0:54.0.16" | "7-0:54.0.20" | "7-0:54.0.22")
                )
            });
        let marker = |number: &str, point: &str| {
            mako_engine::registry::reference_tag(&serde_json::json!([
                "gas-register",
                sender,
                receiver,
                number,
                point
            ]))
        };
        let mut points = std::collections::BTreeSet::new();
        if pid == 13002 && validation_passed {
            for z in zaehlerstaende {
                if let Some(point) = z.melo_id.as_deref() {
                    points.insert(marker(document, point));
                }
            }
        }
        let cancellable = (pid == 13002 && validation_passed && !zaehlerstaende.is_empty())
            .then(|| crate::orchestrator::market_reference::reading_document(msg, document))
            .flatten();
        let mut keys = vec![receipt.contents.as_str()];
        keys.extend(cancellable.as_deref());
        keys.extend(points.iter().map(String::as_str));
        if !location_id.as_str().is_empty() {
            keys.push(location_id.as_str());
        }
        if has_agi {
            let Some(number) = header_order_reference(msg, "AGI") else {
                return Ok(unmatched);
            };
            let reading_key =
                mako_service::market_reference::document_key(17102, receiver, sender, number);
            let owners = self
                .store
                .as_process_registry()
                .lookup_correlated(self.tenant_id, &reading_key)
                .await?;
            if !owners.is_empty() {
                if !adapters::only_delivery_location(msg, location_id.as_str()) {
                    return Ok(unmatched);
                }
                if quality {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: NAME,
                        reason: "unexpected_reading_product",
                    });
                }

                let prior =
                    serde_json::json!(["inbound-market-document", sender, receiver, 13002, number])
                        .to_string();
                if pid == 13009
                    && !self
                        .store
                        .as_process_registry()
                        .lookup_correlated(self.tenant_id, &prior)
                        .await?
                        .is_empty()
                {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: NAME,
                        reason: "ambiguous_market_reference",
                    });
                }
                keys.push(&receipt.address);
                return self
                    .resume_by_key_indexing::<GeliGasMsconsWorkflow>(
                        inbound,
                        &reading_key,
                        NAME,
                        cmd.clone(),
                        &[],
                        &keys,
                    )
                    .await;
            }
            if quality {
                if !validation_passed {
                    return Ok(unmatched);
                }
                let original =
                    mako_service::market_reference::document_key(17103, receiver, sender, number);
                keys.push(&receipt.address);
                return self
                    .resume_by_key_indexing::<GeliGasDatenabrufWorkflow>(
                        inbound,
                        &original,
                        mako_geli_gas::datenabruf::WORKFLOW_NAME,
                        mako_geli_gas::GeliGasDatenabrufCommand::ReceiveQuality {
                            original: number.into(),
                            document: document.into(),
                            issuer: sender.into(),
                            recipient: receiver.into(),
                            readings: reads.clone(),
                        },
                        &[],
                        &keys,
                    )
                    .await;
            }
            // A correction names the MSCONS that supplied the prior reading in the same direction.
            if pid != 13009
                || reads.is_empty()
                || reads
                    .iter()
                    .any(|r| r.melo_id.is_none() || r.obis_code.as_deref() != Some("7-0:33.86.0"))
            {
                return Ok(unmatched);
            }
            let prior =
                serde_json::json!(["inbound-market-document", sender, receiver, 13002, number])
                    .to_string();
            let candidates = self
                .store
                .as_process_registry()
                .lookup_correlated(self.tenant_id, &prior)
                .await?;
            let identity = match response_identity(candidates, NAME) {
                Ok(id) => id,
                Err(outcome) => return Ok(outcome),
            };
            for reading in reads {
                let key = marker(number, reading.melo_id.as_deref().unwrap_or_default());
                let confirmed = self
                    .store
                    .as_process_registry()
                    .lookup_correlated(self.tenant_id, &key)
                    .await?;
                if !confirmed
                    .iter()
                    .any(|id| id.process_id == identity.process_id)
                {
                    return Ok(unmatched);
                }
            }
        } else if quality {
            return Ok(unmatched);
        }
        self.spawn_or_resume_keyed::<GeliGasMsconsWorkflow>(
            inbound,
            &receipt.address,
            NAME,
            cmd.clone(),
            fv,
            &[],
            &keys,
            Some(occupied_by_own_reference),
        )
        .await
    }
}

/// The NB's answer window on an inbound Datenabruf ORDERS, from the instant it
/// arrived.
///
/// - **17103** (Anfrage Brennwert / Zustandszahl, LF → NB): „spätestens 10
///   Werktage nach Eingang der Anfrage des Lieferanten, aber nicht vor dem 10.
///   Werktag des Monats der auf den Monat folgt, in den das Ende der … Zeitspanne
///   fällt" (BK7-24-01-009 GeLi Gas 3.0 Kap. 4.2, S. 13) —
///   [`fristen::antwort::brennwert_zustandszahl_due`]. The Zeitspanne's end is
///   the `SG29 DTM+164` the ORDERS AHB 1.1b Kap. 4.1.3 makes Muss; an Anfrage
///   without one cannot be given its window and is refused, never given the
///   ten Werktage alone, which would report every Anfrage about the running or
///   the previous month late.
/// - **17104** (Anfrage des MSB Gas an den NB Strom): a Geschäftsdatenanfrage
///   of GPKE Teil 4 (PID overview 4.0, lfd. Nr. 25560), „spätester ÜZ ist 1 WT
///   nach dem ÜZ von Nr. 1" (Kap. 3.2 Nr. 2, S. 30).
fn datenabruf_antwort_due(
    msg: &AnyMessage,
    pid: u32,
    received_at: OffsetDateTime,
) -> Result<OffsetDateTime, EngineError> {
    if pid == 17104 {
        return Ok(fristen::antwort::FristShape::EndOfWerktag(
            fristen::antwort::GESCHAEFTSDATENANFRAGE_WERKTAGE,
        )
        .due_at(received_at, HolidayCalendar::BdewMaKo));
    }
    let zeitspanne_bis = brennwert_zeitspanne_bis(msg).ok_or_else(|| {
        EngineError::Deserialization(
            "ORDERS 17103 carries no readable SG29 DTM+164 (Ende Zeitraum für Wertanfrage, \
             ORDERS AHB 1.1b Kap. 4.1.3) — the GNB's answer window (GeLi Gas 3.0 Kap. 4.2) \
             cannot be computed without it"
                .into(),
        )
    })?;
    Ok(fristen::antwort::brennwert_zustandszahl_due(
        received_at,
        zeitspanne_bis,
        HolidayCalendar::BdewMaKo,
    ))
}

/// The last Gastag of a 17103's Zeitspanne, from its `DTM+164`.
///
/// The Ende is the instant the Zeitspanne ends — the beginning of the Gastag
/// after its last one, 06:00 gesetzliche deutsche Zeit (Allgemeine Festlegungen
/// V6.1d Kap. 3.1). The last Gastag is the one holding the instant just before
/// it. Only its month enters the window, so an Ende stamped on the Strom day
/// boundary (00:00) names the same Gastag and is read, not refused: the
/// message is inbound and must stay representable.
fn brennwert_zeitspanne_bis(msg: &AnyMessage) -> Option<time::Date> {
    let AnyMessage::Orders(o) = msg else {
        return None;
    };
    let dtm = o.dtm().iter().find(|d| d.qualifier == "164")?;
    let ende = crate::adapters::parse_dtm_datetime(dtm.value.as_deref()?, dtm.format.as_deref())?;
    let davor = fristen::in_berlin(ende - time::Duration::NANOSECOND);
    if davor.time() < fristen::Sparte::Gas.tagesbeginn() {
        davor.date().previous_day()
    } else {
        Some(davor.date())
    }
}

/// EBD 4.3 ch. 13.5.1 pp. 719–720 and UTILMD Gas AHB 1.2 ch. 5.4 pp. 37–38.
fn decommission_reply(msg: &AnyMessage, pid: u32) -> Option<String> {
    let AnyMessage::Utilmd(u) = msg else {
        return None;
    };
    let [tx] = u.transactions() else {
        return None;
    };
    let base = gas_reply_key(msg, 44_007)?;
    let status = u.single_answer()?;
    if tx.locations.len() != 1
        || tx
            .sts
            .iter()
            .filter(|s| s.category.as_deref() == Some("7"))
            .count()
            != 1
        || ["93", "159"]
            .iter()
            .any(|q| tx.dtm.iter().filter(|d| d.qualifier == *q).count() > 1)
    {
        return None;
    }
    let date =
        |q| adapters::prozesstag(adapters::sg4_dtm(Some(tx), q), mako_fristen::Sparte::Gas).ok();
    let end = date("93")?;
    let balance = date("159")?;
    if tx.transaktionsgrund()?.grund != "Z33" || u.bgm()?.document_code != "E02" {
        return None;
    }
    let decision =
        mako_pruefung::codes::lookup(mako_pruefung::codes::EBD_ABMELDUNG_GAS, &status.code)?;
    let confirm = pid == 44008;
    let list = if confirm { "G_0067" } else { "G_0068" };
    if status.codeliste.as_deref() != Some(list)
        || decision.ist_zustimmung()? != confirm
        || end.is_some() != confirm
        || !confirm && balance.is_some()
        || decision.braucht_bemerkung
            && !tx.ftx.iter().any(|f| {
                f.qualifier == "ACB" && f.text.as_deref().is_some_and(|t| !t.trim().is_empty())
            })
    {
        return None;
    }
    Some(
        crate::orchestrator::market_reference::gas_decommission_reply(
            &base,
            tx.meldepunkt()?,
            end.as_deref(),
            balance.as_deref(),
        ),
    )
}

/// The Gas answer echoes the original category and IDE (UTILMD AHB Gas 1.2 pp. 26–28, 29–33, 39–42, 43–48).
fn gas_reply_key(msg: &AnyMessage, original_pid: u32) -> Option<String> {
    let AnyMessage::Utilmd(u) = msg else {
        return None;
    };
    let original = adapters::original_utilmd_transaction(u)?;
    let (respondent, requester) = adapters::message_parties(msg)?;
    Some(crate::orchestrator::market_reference::gas_reply_key(
        original_pid,
        requester,
        respondent,
        &u.bgm()?.document_code,
        original,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    /// The MSB Gas asks the NB Strom (17104): a Geschäftsdatenanfrage, due one
    /// Werktag after it arrived (GPKE Teil 4 Kap. 3.2 Nr. 2) — here across the
    /// end of summer time, Friday 23.10.2026 to Monday 26.10.2026 MEZ.
    #[test]
    fn an_anfrage_vom_msb_gas_is_due_the_next_werktag() {
        let msg = edi_energy::parse(
            b"UNA:+.? 'UNB+UNOC:3+9800555000006:502+9900357000004:500+261023:1000+1++TL'\
              UNH+1+ORDERS:D:09B:UN:1.4c'BGM+Z14+1'DTM+137:202610231000?+00:303'\
              RFF+Z13:17104'NAD+MS+9800555000006::332'NAD+MR+9900357000004::293'\
              UNS+S'UNT+8+1'UNZ+1+1'",
        )
        .expect("parses");
        let due = datenabruf_antwort_due(&msg, 17104, datetime!(2026-10-23 10:00 UTC))
            .expect("17104 needs no Zeitspanne");
        assert_eq!(due, datetime!(2026-10-26 23:59:59.999_999_999 +01:00));
    }
}
