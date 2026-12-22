//! GPKE (Strom) ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery, extraction helpers, and the consent gate live in `super`.

use super::*;

impl EdifactIngestDispatcher {
    /// Phase-2 dispatch arms for the GPKE (Strom) workflow family:
    /// `gpke-sperrung`
    /// `gpke-sperrung-lf`
    /// `gpke-supplier-change`
    /// `gpke-lf-abmeldung`
    /// `gpke-nb-lieferende`
    /// `gpke-lf-anmeldung`
    /// `gpke-allokationsliste`
    /// `gpke-abrechnung`
    /// `gpke-konfiguration`
    /// `gpke-stornierung`
    /// `gpke-ankuendigung-zuordnung-lf`
    /// `gpke-neuanlage`
    /// `gpke-anfrage-bestellung`
    /// `gpke-partin`
    /// `gpke-messwerte`
    /// `gpke-utilts`
    /// `gpke-datenabruf`
    /// `gpke-datenabruf-msb`
    /// `gpke-sperrung-msb`
    /// `gpke-geschaeftsdatenanfrage`
    /// `gpke-konfiguration-aenderung`
    pub(super) async fn dispatch_gpke(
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
            // ── GPKE Sperrung — NB side ───────────────────────────────────────
            // PIDs 17115/17117: Sperrauftrag / Entsperrauftrag (LF → NB) — spawn.
            // PIDs 19118/19119: MSB → NB Antwort — resume.
            "gpke-sperrung" => match pid {
                17115 | 17117 => {
                    let cmd = adapters::gpke_sperrung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Business answer Frist: „spätester ÜT ist der 1. WT nach
                    // dem ÜT" for the ORDRSP 19116/19117 (GPKE Teil 2
                    // Kap. 3.5.1.2 / 3.5.2.2 Prozessschritt 2) — a Werktag
                    // deadline, not 24 wall-clock hours. The APERAK window is
                    // a separate clock, opened by `dispatch` for every message.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    let key = received_suspension_key(msg, pid).unwrap_or_default();
                    let _guard = self.key_locks.acquire(malo_id.as_str()).await;
                    self.spawn_or_resume_keyed::<GpkeSperrungWorkflow>(
                        inbound,
                        &key,
                        "gpke-sperrung",
                        cmd,
                        &fv,
                        &[(mako_gpke::SPERRUNG_WINDOW_LABEL, process_due_at)],
                        &[malo_id.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                19118 | 19119 => {
                    let cmd = adapters::gpke_sperrung_msb_response_registry().dispatch(raw, &fv)?;
                    let key = blocking_order_reply_key(msg, pid, mako_engine::types::Sparte::Strom);
                    self.resume_by_key::<GpkeSperrungWorkflow>(inbound, &key, "gpke-sperrung", cmd)
                        .await
                }
                39000 => {
                    let cmd = adapters::gpke_sperrung_stornierung_registry().dispatch(raw, &fv)?;
                    let order_ref = received_suspension_key(msg, pid).unwrap_or_default();
                    self.resume_by_key::<GpkeSperrungWorkflow>(
                        inbound,
                        &order_ref,
                        "gpke-sperrung",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-sperrung",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GPKE Sperrung — LF side ───────────────────────────────────────
            // PIDs 19116/19117: Bestätigung/Ablehnung Sperrauftrag (NB → LF) — resume.
            "gpke-sperrung-lf" => match pid {
                // 19116/19117 answer the Sperrauftrag (ORDERS 17115);
                // 19128/19129 answer the Stornierung (ORDCHG 39000);
                // 21039 is the IFTSTA Auftragsstatus after execution.
                19116 | 19117 | 19128 | 19129 | 21039 => {
                    let cmd = adapters::gpke_sperrung_lf_registry().dispatch(raw, &fv)?;
                    if let mako_gpke::SperrungLfCommand::ReceiveIftsta {
                        document_at,
                        receiver,
                        ..
                    } = &cmd
                    {
                        if *document_at > received_at {
                            return Err(EngineError::Deserialization(
                                "IFTSTA document date exceeds receipt".into(),
                            ));
                        }
                        if self.mp_id_registry.as_ref().is_some_and(|registry| {
                            registry.ahb_rolle(receiver.as_str()) != Some("LF")
                                || registry.sparte_of(receiver.as_str())
                                    != Some(crate::party_registry::RoleSparte::Strom)
                        }) {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "gpke-sperrung-lf",
                                reason: "unaddressed_recipient",
                            });
                        }
                    }
                    let key = supplier_suspension_reply_key(msg, pid, &cmd).unwrap_or_default();
                    self.resume_by_key::<GpkeSperrungLfWorkflow>(
                        inbound,
                        &key,
                        "gpke-sperrung-lf",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-sperrung-lf",
                    reason: "pid_not_in_resume_table",
                }),
            },
            // ── GPKE SupplierChange — NB side ────────────────────────────────
            // PIDs 55001, 55004, 55077: Anmeldung / Abmeldung (LF → NB) — spawn.
            "gpke-supplier-change" => match pid {
                // Drive off the workflow's own Anfrage set rather than a copy:
                // a hardcoded list drifts from the router registration, and a
                // PID missing here is dropped silently. `UTILMD_ANFRAGE_PIDS`
                // is the set `SendAntwort` can answer — `response_pid_for`
                // maps each to its Bestätigung and Ablehnung — so a spawned
                // process can always be carried to its answer.
                p if mako_gpke::UTILMD_ANFRAGE_PIDS.contains(&p) => {
                    let cmd = adapters::gpke_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Business answer Frist, per PID, from the GPKE Teil 2
                    // table in `mako_gpke::antwortfrist` — 11:00 Uhr des 1. WT
                    // nach dem ÜT for an Anmeldung (55001/55077), 06:00 for an
                    // Abmeldung (55004). The APERAK window is a separate
                    // clock, opened by `dispatch` for every message.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    let mako_gpke::SupplierChangeCommand::ReceiveUtilmd {
                        sender,
                        receiver,
                        vorgangsnummer: Some(reference),
                        ..
                    } = &cmd
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-supplier-change",
                            reason: "missing_market_reference",
                        });
                    };
                    let key = format!(
                        "gpke-supplier-request:{}",
                        serde_json::json!([pid, sender.as_str(), receiver.as_str(), reference])
                    );
                    self.spawn_or_resume_keyed::<GpkeSupplierChangeWorkflow>(
                        inbound,
                        &key,
                        "gpke-supplier-change",
                        cmd,
                        &fv,
                        &[(mako_gpke::GPKE_PROCESS_RESPONSE_LABEL, process_due_at)],
                        &[malo_id.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-supplier-change",
                    reason: "pid_not_in_spawn_table",
                }),
            },
            // ── GPKE LF-Abmeldung — LF side (NB-initiated Lieferende) ───────
            //
            // PID 55007: Ankündigung NB-seitiges Lieferende (NB → LFN) — spawn.
            //
            // The NB proactively terminates a supply relationship (§41 EnWG or
            // judicial order). The LF receives PID 55007 and responds with
            // PID 55008 (Bestätigung) or 55009 (Ablehnung) via ERP command
            // `gpke.nb-lieferende.bestaetigen` / `.ablehnen`.
            //
            // Note: PIDs 55007–55009 are present in UTILMD AHB Strom 2.1
            // (FV2025-10-01). They were NOT removed by BK6-22-024 (LFW24);
            // only the LF-initiated processes (55001/55002) were redesigned
            // to meet the § 20a EnWG 24-hour switch. The answer window for
            // 55007–55009 is the one `mako_fristen::antwort` publishes.
            "gpke-lf-abmeldung" => match pid {
                55007 => {
                    let cmd = adapters::gpke_lf_abmeldung_registry().dispatch(raw, &fv)?;
                    let AnyMessage::Utilmd(u) = msg else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-lf-abmeldung",
                            reason: "pid_not_in_spawn_table",
                        });
                    };
                    let Some((nb, lf)) = adapters::message_parties(msg) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-lf-abmeldung",
                            reason: "missing_market_reference",
                        });
                    };
                    let [transaction] = u.transactions() else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-lf-abmeldung",
                            reason: "missing_market_reference",
                        });
                    };
                    if matches!(
                        &cmd,
                        mako_gpke::LfAbmeldungCommand::ReceiveBeendigung { .. }
                    ) {
                        let reference = referenz_vorgangsnummer(msg);
                        let key = if reference.trim().is_empty() {
                            String::new()
                        } else {
                            mako_gpke::lf_abmeldung::vorgang_key(nb, lf, reference)
                        };
                        return self
                            .resume_by_key::<GpkeLfAbmeldungWorkflow>(
                                inbound,
                                &key,
                                "gpke-lf-abmeldung",
                                cmd,
                            )
                            .await;
                    }
                    let malo_id = extract_malo_from_msg(msg);
                    let received = received_at;
                    // 05:00 Uhr des 1. WT nach dem ÜT (GPKE Teil 2, SD
                    // Lieferende von NB an LF Prozessschritt 2).
                    let process_due_at = antwort_due_at(pid, received);
                    // Indexed under its own `SG4 IDE+24` as well, the key the
                    // NB's Nr. 3 restates in `SG6 RFF+TN`.
                    let Some(reference) = transaction
                        .vorgangsnummer()
                        .filter(|r| !r.trim().is_empty() && transaction.ide.qualifier == "24")
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-lf-abmeldung",
                            reason: "missing_market_reference",
                        });
                    };
                    let key = mako_gpke::lf_abmeldung::vorgang_key(nb, lf, reference);
                    let receipt = match self
                        .market_document_receipt(msg, "gpke-lf-abmeldung")
                        .await?
                    {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.spawn_or_resume_keyed::<GpkeLfAbmeldungWorkflow>(
                        inbound,
                        &key,
                        "gpke-lf-abmeldung",
                        cmd,
                        &fv,
                        &[(mako_gpke::LF_ABMELDUNG_ANTWORT_WINDOW_LABEL, process_due_at)],
                        &[malo_id.as_str(), &receipt.address, &receipt.contents],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-lf-abmeldung",
                    reason: "pid_not_in_spawn_table",
                }),
            },
            // PIDs 55008/55009 — the LF's answer to the NB's own 55007 (GPKE
            // Teil 2 Kap. 2.5.2.2 Nr. 2). Resumes the process
            // `gpke.nb-lieferende.ankuendigen` spawned, under the Ankündigung's
            // Vorgangsnummer its `SG6 RFF+TN` names: neither answer carries an
            // `SG5` Lokation. Never a spawn — an answer with no Ankündigung
            // behind it has nothing to answer.
            "gpke-nb-lieferende" => match pid {
                55008 | 55009 => {
                    let cmd = adapters::gpke_nb_lieferende_antwort_registry(received_at)
                        .dispatch(raw, &fv)?;
                    let key =
                        addressed_reply_key(msg, "E02", mako_gpke::nb_lieferende::nb_vorgang_key);
                    self.resume_by_key::<mako_gpke::GpkeNbLieferendeWorkflow>(
                        inbound,
                        &key,
                        "gpke-nb-lieferende",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-nb-lieferende",
                    reason: "pid_not_in_resume_table",
                }),
            },
            // PID 55010 (Anfrage zur Beendigung der Zuordnung, NB → LFA) — GPKE
            // Teil 2. LFA-role makod receives 55010, answers 55011/55012.
            "gpke-beendigung-zuordnung" => {
                match pid {
                    // The reply reverses the peers and references the 55010's SG4 IDE+24.
                    55011 | 55012 => {
                        let cmd = adapters::gpke_beendigung_zuordnung_antwort_registry(received_at)
                            .dispatch(raw, &fv)?;
                        let key = addressed_reply_key(
                            msg,
                            "E02",
                            mako_gpke::beendigung_zuordnung::antwort_key,
                        );
                        self.resume_by_key::<GpkeBeendigungZuordnungWorkflow>(
                            inbound,
                            &key,
                            "gpke-beendigung-zuordnung",
                            cmd,
                        )
                        .await
                    }
                    55010 => {
                        let cmd =
                            adapters::gpke_beendigung_zuordnung_registry().dispatch(raw, &fv)?;
                        let malo_id = extract_malo_from_msg(msg);
                        let received = received_at;
                        // 09:00 Uhr des 1. WT nach dem ÜT (GPKE Teil 2, SD
                        // Lieferbeginn Prozessschritt 4).
                        let process_due_at = antwort_due_at(pid, received);
                        let decision_key =
                            mako_gpke::beendigung_zuordnung::lfa_key(malo_id.as_str());
                        let mako_gpke::BeendigungZuordnungCommand::ReceiveAnfrage {
                            sender,
                            receiver,
                            vorgang,
                            message_ref,
                            ..
                        } = &cmd
                        else {
                            unreachable!("the 55010 adapter builds ReceiveAnfrage");
                        };
                        // An invalid inquiry can still receive an APERAK under its own message reference.
                        let key = format!(
                            "lf:{}",
                            mako_gpke::beendigung_zuordnung::antwort_key(
                                sender.as_str(),
                                receiver.as_str(),
                                vorgang
                                    .vorgangsnummer
                                    .as_deref()
                                    .unwrap_or(message_ref.as_str())
                            )
                        );
                        self.spawn_or_resume_keyed::<GpkeBeendigungZuordnungWorkflow>(
                            inbound,
                            &key,
                            "gpke-beendigung-zuordnung",
                            cmd,
                            &fv,
                            &[(
                                mako_gpke::BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL,
                                process_due_at,
                            )],
                            &[malo_id.as_str(), &decision_key],
                            Some(occupied_by_own_reference),
                        )
                        .await
                    }
                    _ => Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-beendigung-zuordnung",
                        reason: "pid_not_in_spawn_table",
                    }),
                }
            }
            // PIDs 55036/55037/55038 (Zuordnungs-Meldungen, NB → LFN/LFA/LFZ)
            // — GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 2 / 10 / 13.
            //
            // **No business deadline is registered.** There is no
            // Antwortnachricht, so nothing can be late on the receiving side;
            // the Frist these carry is the *sender's*, and it lives on the
            // NB-side process. Registering one here would fire on every
            // Meldung mako ever receives.
            "gpke-zuordnungsmeldung" => {
                if mako_gpke::ZUORDNUNGSMELDUNG_PIDS.contains(&pid) {
                    let cmd = adapters::gpke_zuordnungsmeldung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // No business deadline: there is no Antwortnachricht to be
                    // late with. The APERAK window `dispatch` opens is retired
                    // when the Anerkennung enqueued with the event is
                    // delivered.
                    //
                    // Guarded with an always-`false` occupancy verdict: three
                    // Meldungen are owed on one MaLo around a single
                    // Lieferbeginn, so the second must spawn its own process
                    // rather than resume the first — which would refuse it as
                    // an invalid state transition and drop the message.
                    self.spawn_or_resume_guarded::<mako_gpke::GpkeZuordnungsmeldungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-zuordnungsmeldung",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-zuordnungsmeldung",
                        reason: "pid_not_in_spawn_table",
                    })
                }
            }
            // PID 55016 (Kündigung, LFN → LFA) — GPKE Teil 2 Kap. 1.2. Its own
            // workflow rather than `gpke-supplier-change`: both are keyed by
            // Marktlokation, and an integrated NB+LF deployment runs the NB's
            // Anmeldung on the same MaLo.
            "gpke-kuendigung" => match pid {
                55016 => {
                    let cmd = adapters::gpke_kuendigung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    let received = received_at;
                    // Ablauf des 1. WT nach dem ÜT (GPKE Teil 2, SD Kündigung
                    // Prozessschritt 2).
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_guarded::<mako_gpke::GpkeKuendigungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-kuendigung",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::kuendigung::KUENDIGUNG_ANTWORT_WINDOW_LABEL,
                            process_due_at,
                        )],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-kuendigung",
                    reason: "pid_not_in_spawn_table",
                }),
            },
            // ── GPKE Ersatz-/Grundversorgung (§36/§38 EnWG) ─────────────────
            //
            // PID 55013 (Anmeldung/Zuordnung EOG, NB → LF) — spawn the E/G
            // responder. The answer window (15:00 next Werktag) is registered
            // by the workflow itself from `received_at`.
            // PIDs 55014/55015 (Bestätigung/Ablehnung, LF → NB) — resume the
            // NB initiator under `eog_nb_vorgang_key` of the answer's `SG6
            // RFF+TN`, the 55013's Vorgangsnummer `gpke.eog.anmelden`
            // registered. Neither answer names a Lokation (UTILMD AHB Strom
            // 2.2 Kap. 8.6, S. 127), so the Referenz is the only key; and
            // never the bare MaLo, on a combined NB+LF deployment the E/G's
            // process answering the same Anmeldung runs there. Never a spawn:
            // an answer with no Anmeldung behind it has nothing to answer.
            "gpke-eog" => match pid {
                55013 => {
                    let cmd = adapters::gpke_eog_registry(received_at).dispatch(raw, &fv)?;
                    let (Some((nb, lf)), AnyMessage::Utilmd(u)) =
                        (adapters::message_parties(msg), msg)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-eog",
                            reason: "missing_market_reference",
                        });
                    };
                    let [tx] = u.transactions() else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-eog",
                            reason: "missing_market_reference",
                        });
                    };
                    let reference = match &cmd {
                        mako_gpke::EogCommand::ReceiveAssignment { original, .. } => {
                            Some(original.as_str())
                        }
                        _ => tx
                            .vorgangsnummer()
                            .filter(|v| tx.ide.qualifier == "24" && !v.trim().is_empty()),
                    };
                    let key = reference.map_or_else(String::new, |reference| {
                        format!(
                            "gpke-received-eog:{}",
                            serde_json::json!([nb, lf, reference])
                        )
                    });
                    if matches!(cmd, mako_gpke::EogCommand::ReceiveAssignment { .. }) {
                        return self
                            .resume_by_key::<mako_gpke::GpkeEogWorkflow>(
                                inbound, &key, "gpke-eog", cmd,
                            )
                            .await;
                    }
                    let malo_id = extract_malo_from_msg(msg);
                    self.spawn_or_resume_keyed::<mako_gpke::GpkeEogWorkflow>(
                        inbound,
                        &key,
                        "gpke-eog",
                        cmd,
                        &fv,
                        &[],
                        &[malo_id.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                55014 | 55015 => {
                    let cmd = adapters::gpke_eog_registry(received_at).dispatch(raw, &fv)?;
                    let key = addressed_reply_key(msg, "E01", mako_gpke::eog_nb_vorgang_key);
                    self.resume_by_key::<mako_gpke::GpkeEogWorkflow>(inbound, &key, "gpke-eog", cmd)
                        .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-eog",
                    reason: "pid_not_in_spawn_table",
                }),
            },
            // ── GPKE Teil 4 Stammdatenänderung ──────────────────────────────
            // Änderung PIDs spawn a Berechtigter process (apply + Rückmeldung);
            // Rückmeldung PIDs resume a change we initiated. The 2-WT
            // Rückmeldung window is registered by the workflow.
            "gpke-stammdatenaenderung" => {
                let malo_id = extract_malo_from_msg(msg);
                if mako_gpke::is_aenderung_pid(pid) {
                    let mut cmd =
                        adapters::gpke_stammdaten_registry(received_at).dispatch(raw, &fv)?;
                    if pid == 55_691 {
                        let receipt = inbound.receipt_key.ok_or_else(|| {
                            EngineError::Deserialization(
                                "55691 requires authenticated receipt".into(),
                            )
                        })?;
                        let origin = crate::transport::message_evidence::paket_origin(
                            &self.store,
                            self.tenant_id,
                            receipt,
                        )
                        .await?;
                        let mako_gpke::StammdatenCommand::ReceiveAenderung {
                            paket: Some(change),
                            ..
                        } = &mut cmd
                        else {
                            return Err(EngineError::Deserialization(
                                "55691 lacks dated operations".into(),
                            ));
                        };
                        change.origin = Some(origin);
                    }

                    if matches!(pid, 55_218 | 55_691) {
                        let name = mako_gpke::stammdatenaenderung::WORKFLOW_NAME;
                        let receipt = match self.market_document_receipt(msg, name).await? {
                            Ok(r) => r,
                            Err(outcome) => return Ok(outcome),
                        };
                        let mako_gpke::StammdatenCommand::ReceiveAenderung {
                            vorgangsnummer,
                            sender,
                            receiver,
                            validation_passed,
                            ..
                        } = &cmd
                        else {
                            unreachable!("the Änderung adapter returns the received change")
                        };
                        let doc_key = mako_gpke::utilmd_transaction_key(
                            pid,
                            sender.as_str(),
                            receiver.as_str(),
                            vorgangsnummer,
                        );
                        let mut keys = vec![receipt.contents.as_str(), malo_id.as_str()];
                        if *validation_passed {
                            keys.push(&doc_key);
                        }
                        return self
                            .spawn_or_resume_keyed::<mako_gpke::GpkeStammdatenaenderungWorkflow>(
                                inbound,
                                &receipt.address,
                                name,
                                cmd.clone(),
                                &fv,
                                &[],
                                &keys,
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    self.spawn_or_resume_guarded::<mako_gpke::GpkeStammdatenaenderungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-stammdatenaenderung",
                        cmd,
                        &fv,
                        &[],
                        |s| !s.is_terminal(),
                    )
                    .await
                } else if mako_gpke::is_rueckmeldung_pid(pid) {
                    let name = mako_gpke::stammdatenaenderung::WORKFLOW_NAME;
                    let key = addressed_reply_key(msg, "E03", |sender, receiver, tx| {
                        mako_gpke::utilmd_transaction_key(pid, sender, receiver, tx)
                    });
                    if key.is_empty() {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: name,
                            reason: "no_correlation_key",
                        });
                    }
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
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
                    let cmd = adapters::gpke_stammdaten_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_by_key_indexing::<mako_gpke::GpkeStammdatenaenderungWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-stammdatenaenderung",
                        reason: "pid_not_in_spawn_table",
                    })
                }
            }
            // ── GPKE LF-Anmeldung — LF side ─────────────────────────────────
            // The NB's (or LFA's) Antwort — resume: 55002/55003 Bestätigung/
            // Ablehnung Anmeldung verb. MaLo, 55078/55080 the same for an erz.
            // MaLo, 55005/55006 Abmeldung, 55017/55018 Kündigung.
            "gpke-lf-anmeldung" => match pid {
                reply
                    if let Some((original, _)) =
                        mako_gpke::lf_anmeldung::original_supplier_request(reply) =>
                {
                    let cmd = adapters::gpke_lf_anmeldung_registry().dispatch(raw, &fv)?;
                    let category = match original {
                        55004 => "E02",
                        55016 => "E35",
                        _ => "E01",
                    };
                    let key = addressed_reply_key(msg, category, |lf, peer, transaction| {
                        mako_gpke::utilmd_transaction_key(original, lf, peer, transaction)
                    });
                    let name = "gpke-lf-anmeldung";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.resume_by_key_indexing::<GpkeLfAnmeldungWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                }
                // The NB's answer to the LF's Anmeldung neue Marktlokation —
                // resume under the Anmeldung's Vorgangsnummer, which the answer
                // restates in `SG6 RFF+TN` (Muss on 55602–55605, UTILMD AHB
                // Strom 2.2 S. 99, 114). The Marktlokation is no key: the
                // Anmeldung named it only „Wenn bekannt" ([165]). The one a
                // Bestätigung names becomes a key of the process.
                answer
                    if let Some((_, original, _)) =
                        mako_gpke::lf_anmeldung::NEUANLAGE_ANTWORTEN
                            .iter()
                            .find(|(response, _, _)| *response == answer) =>
                {
                    let key = addressed_reply_key(msg, "E01", |lf, nb, reference| {
                        mako_gpke::utilmd_transaction_key(*original, lf, nb, reference)
                    });
                    let cmd = adapters::gpke_lf_neuanlage_antwort_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    let extra: Vec<&str> = [malo_id.as_str()]
                        .into_iter()
                        .filter(|m| !m.is_empty())
                        .collect();
                    self.resume_by_key_indexing::<GpkeLfAnmeldungWorkflow>(
                        inbound,
                        &key,
                        "gpke-lf-anmeldung",
                        cmd,
                        &[],
                        &extra,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-lf-anmeldung",
                    reason: "pid_not_in_resume_table",
                }),
            },
            "gpke-allokationsliste" => match pid {
                19110 | 19115 => {
                    let Some(((respondent, requester), number)) = adapters::message_parties(msg)
                        .zip(
                            crate::orchestrator::market_reference::header_order_reference(
                                msg, "ON",
                            ),
                        )
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-allokationsliste",
                            reason: "no_correlation_key",
                        });
                    };
                    let key = if pid == 19110 {
                        mako_gabi_gas::mmma::anforderung_key(requester, respondent, number)
                    } else {
                        mako_service::market_reference::document_key(
                            17114, requester, respondent, number,
                        )
                    };
                    let name = "gpke-allokationsliste";
                    let owners = self
                        .store
                        .as_process_registry()
                        .lookup_correlated(self.tenant_id, &key)
                        .await?;
                    let identity = match response_identity(owners, name) {
                        Ok(identity) => identity,
                        Err(outcome) => return Ok(outcome),
                    };
                    let cmd =
                        adapters::gpke_allokationsliste_ordrsp_registry().dispatch(raw, &fv)?;
                    self.resume_identity::<GpkeAllokationslisteWorkflow>(
                        inbound, name, identity, cmd,
                    )
                    .await
                }
                13014 => {
                    let cmd =
                        adapters::gpke_allokationsliste_mscons_registry().dispatch(raw, &fv)?;
                    let unassigned = IngestOutcome::Skipped {
                        workflow_name: "gpke-allokationsliste",
                        reason: "no_correlation_key",
                    };
                    let Some(((sender, receiver), document)) =
                        adapters::message_parties(msg).zip(adapters::document_number(msg))
                    else {
                        return Ok(unassigned);
                    };
                    // MSCONS AHB 3.1g ch. 10.3 p. 127 [543]: only the ÜNB → NB delivery names a 17114.
                    // In 3.2 the AGI column belongs to 13013 alone.
                    let has_agi = msg
                        .segments()
                        .iter()
                        .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AGI"));
                    if has_agi {
                        let Some(reference) =
                            crate::orchestrator::market_reference::header_order_reference(
                                msg, "AGI",
                            )
                            .filter(|_| {
                                fv.as_str() == "FV2026-04-01" && inbound.rolle != Some("LF")
                            })
                        else {
                            return Ok(unassigned);
                        };
                        let key = mako_service::market_reference::document_key(
                            17114, receiver, sender, reference,
                        );
                        return self
                            .resume_by_key::<GpkeAllokationslisteWorkflow>(
                                inbound,
                                &key,
                                "gpke-allokationsliste",
                                cmd,
                            )
                            .await;
                    }
                    if fv.as_str() == "FV2026-04-01" && inbound.rolle != Some("LF") {
                        return Ok(unassigned);
                    }
                    let key = mako_service::market_reference::document_key(
                        13014, sender, receiver, document,
                    );
                    self.spawn_or_resume_guarded::<GpkeAllokationslisteWorkflow>(
                        inbound,
                        &key,
                        "gpke-allokationsliste",
                        cmd,
                        &fv,
                        &[],
                        occupied_by_own_reference,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-allokationsliste",
                    reason: "pid_not_in_resume_table",
                }),
            },
            // ── GPKE INVOIC billing — PIDs 31001/31002/31005/31006 ───────────
            //
            // The NB (invoicer) sends an INVOIC to the LF (payer).  `makod`
            // acting as the LF receives the INVOIC and spawns a new billing
            // process.  The settlement window is the invoice's own Zahlungsziel
            // (`SG8 DTM+265`) — BK6-24-174 GPKE Teil 2 Kap. 3.3.2 and GeLi Gas 3.0
            // Kap. 4.5 both answer „zum Zahlungsziel", never in 24 wall-clock
            // hours.  After spawning, the `ProcessInitiated` outbox
            // message notifies `invoicd`, which runs automated plausibility
            // checks and submits a SettleInvoice or DisputeInvoice command.
            //
            // REMADV 33001–33004 (payer-side payment advice to invoicer) and
            // COMDIS 29001 (invoicer rejects payer's REMADV) resume an
            // existing process keyed on the original invoice message-ref.
            //
            // Regulatory basis: INVOIC AHB 2.8e / 1.0; REMADV AHB 1.0;
            // COMDIS AHB 1.0.
            "gpke-abrechnung" => match pid {
                31001 | 31002 | 31005 | 31006 => {
                    let cmd = adapters::gpke_abrechnung_registry().dispatch(raw, &fv)?;
                    let (key, document_lookup) = inbound_invoice_keys(msg);
                    let due_at = zahlungsziel_due(msg, pid)?;
                    self.spawn_or_resume_keyed::<GpkeAbrechnungWorkflow>(
                        inbound,
                        &key,
                        "gpke-abrechnung",
                        cmd,
                        &fv,
                        &[(mako_gpke::ABRECHNUNG_WINDOW_LABEL, due_at)],
                        &[&document_lookup],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                33001..=33004 => {
                    // REMADV from payer — resume the invoicer-side billing process.
                    let cmd = adapters::gpke_abrechnung_remadv_registry().dispatch(raw, &fv)?;
                    let invoice_ref = invoice_reply_key(msg);
                    self.resume_by_key::<GpkeAbrechnungWorkflow>(
                        inbound,
                        &invoice_ref,
                        "gpke-abrechnung",
                        cmd,
                    )
                    .await
                }
                29001 => {
                    // COMDIS from invoicer — resume the payer-side billing process.
                    let cmd = adapters::gpke_abrechnung_comdis_registry().dispatch(raw, &fv)?;
                    let invoice_ref = invoice_reply_key(msg);
                    self.resume_by_key::<GpkeAbrechnungWorkflow>(
                        inbound,
                        &invoice_ref,
                        "gpke-abrechnung",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-abrechnung",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GPKE Konfiguration — the NB's Einrichtung 17134 ──────────────
            // Outbound only: no ORDRSP answers it (GPKE Teil 3 Kap. 1.3.7.2), and
            // the MSB receives it on `gpke-konfiguration-aenderung`.
            "gpke-konfiguration" => Ok(IngestOutcome::Skipped {
                workflow_name: "gpke-konfiguration",
                reason: "pid_not_in_dispatch_table",
            }),
            // ── GPKE Stornierung — PIDs 55022/55023/55024 ────────────────────
            // PIDs 55022–55024: UTILMD Stornierung Lieferbeginn/Lieferende — spawn.
            "gpke-stornierung" => match pid {
                55022..=55024 => {
                    let cmd = adapters::gpke_stornierung_registry().dispatch(raw, &fv)?;
                    let address =
                        adapters::message_parties(msg).zip(adapters::document_number(msg));
                    let transaction = match msg {
                        AnyMessage::Utilmd(u) => match u.transactions() {
                            [tx] => tx.vorgangsnummer(),
                            _ => None,
                        },
                        _ => None,
                    };
                    let Some((((sender, receiver), document), transaction)) =
                        address.zip(transaction).filter(|((_, d), tx)| {
                            d.trim() == *d && !tx.is_empty() && tx.trim() == *tx
                        })
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-stornierung",
                            reason: "invalid_withdrawal_reference",
                        });
                    };
                    let key = crate::orchestrator::market_reference::strom_withdrawal_key(
                        pid,
                        sender,
                        receiver,
                        document,
                        transaction,
                    );
                    // No published window for the UTILMD Stornierung — the
                    // fallback is an operating convention, not a citation.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_keyed::<GpkeStornierungWorkflow>(
                        inbound,
                        &key,
                        "gpke-stornierung",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::STORNIERUNG_GPKE_ANTWORT_WINDOW_LABEL,
                            process_due_at,
                        )],
                        &[],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-stornierung",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            mako_gpke::generation_assignment::WORKFLOW_NAME => {
                let bad =
                    || EngineError::Deserialization("invalid generation assignment answer".into());
                let AnyMessage::Utilmd(u) = msg else {
                    return Err(bad());
                };
                let [tx] = u.transactions() else {
                    return Err(bad());
                };
                let case = tx
                    .transaktionsgrund()
                    .and_then(|g| g.ergaenzung)
                    .ok_or_else(bad)?;
                let tree = mako_pruefung::ZuordnungsFall::from_ergaenzung(&case)
                    .ok_or_else(bad)?
                    .ebd();
                let answer = tx.antwort().ok_or_else(bad)?;
                let accepted = match (pid, answer.code.as_str()) {
                    (55_608, "A01") => true,
                    (55_609, "A99") => false,
                    _ => return Err(bad()),
                };
                if !adapters::ahb_verdict(msg).0 || answer.codeliste.as_deref() != Some(tree) {
                    return Err(bad());
                }
                let reference = referenz_vorgangsnummer(msg);
                if reference.is_empty() {
                    return Err(bad());
                }
                let nb = msg.nad_receiver().ok_or_else(bad)?;
                let lfn = msg.nad_sender().ok_or_else(bad)?;
                let key = crate::orchestrator::commands_api::generation_assignment::key(
                    nb, lfn, reference,
                );
                let confirmation = if accepted {
                    let start = adapters::prozesstag(
                        tx.dtm.iter().find(|d| d.qualifier == "92"),
                        mako_fristen::Sparte::Strom,
                    )?
                    .ok_or_else(bad)?;
                    let start = time::Date::parse(
                        &start,
                        time::macros::format_description!("[year][month][day]"),
                    )
                    .map_err(|_| bad())?;
                    let end = adapters::prozesstag(
                        tx.dtm.iter().find(|d| d.qualifier == "93"),
                        mako_fristen::Sparte::Strom,
                    )?
                    .as_deref()
                    .map(|d| {
                        time::Date::parse(
                            d,
                            time::macros::format_description!("[year][month][day]"),
                        )
                    })
                    .transpose()
                    .map_err(|_| bad())?;
                    let bilanzkreis = tx
                        .bilanzkreis()
                        .filter(|v| edi_energy::utilmd_codes::BilanzkreisId::new(v).is_ok())
                        .ok_or_else(bad)?;
                    Some(mako_gpke::generation_assignment::Confirmation {
                        start,
                        end,
                        bilanzkreis: bilanzkreis.to_owned(),
                    })
                } else {
                    None
                };
                let cmd = mako_gpke::generation_assignment::Command::Answer {
                    confirmation,
                    nb: mako_engine::types::MarktpartnerCode::new(nb),
                    lfn: mako_engine::types::MarktpartnerCode::new(lfn),
                    case,
                    reference: mako_engine::types::MessageRef::new(reference),
                    message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                    at: received_at,
                };
                self.resume_by_key::<mako_gpke::generation_assignment::WorkflowNb>(
                    inbound,
                    &key,
                    mako_gpke::generation_assignment::WORKFLOW_NAME,
                    cmd,
                )
                .await
            }
            // ── GPKE Ankündigung/Zuordnung LF — PID 55607 ────────────────────
            // PID 55607: UTILMD Ankündigung Zuordnung LF (NB → LFN) — spawn.
            "gpke-ankuendigung-zuordnung-lf" => match pid {
                55607 => {
                    let mut cmd =
                        adapters::gpke_ankuendigung_zuordnung_lf_registry().dispatch(raw, &fv)?;
                    let mako_gpke::AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
                        process_date,
                        validation_passed,
                        answer_due,
                        ..
                    } = &mut cmd
                    else {
                        return Err(EngineError::Deserialization("expected a 55607".into()));
                    };
                    let AnyMessage::Utilmd(u) = msg else {
                        return Err(EngineError::Deserialization("expected UTILMD".into()));
                    };
                    let [tx] = u.transactions() else {
                        return Err(EngineError::Deserialization(
                            "expected one 55607 transaction".into(),
                        ));
                    };
                    let malo = tx.marktlokation().unwrap_or_default();
                    let step3 = u.bgm().is_some_and(|b| b.document_code == "Z89");
                    let original = if step3 {
                        referenz_vorgangsnummer(msg)
                    } else {
                        tx.vorgangsnummer().unwrap_or_default()
                    };
                    let key = format!(
                        "generation-lfn:{}",
                        serde_json::json!([
                            msg.nad_sender(),
                            msg.nad_receiver(),
                            tx.marktlokation(),
                            tx.tranche(),
                            original
                        ])
                    );
                    if step3 {
                        if !*validation_passed || original.is_empty() {
                            return Err(EngineError::Deserialization(
                                "55607 step 3 requires a valid BGM+Z89 and RFF+TN".into(),
                            ));
                        }
                        let cmd = mako_gpke::AnkuendigungZuordnungLfCommand::ReceiveAssignment {
                            original: mako_engine::types::MessageRef::new(original),
                            message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                            start: process_date.clone(),
                            fixed_term: adapters::strom_fixed_term(u, true)?,
                            received_at,
                            case: tx
                                .transaktionsgrund()
                                .and_then(|g| g.ergaenzung)
                                .unwrap_or_default(),
                        };
                        return self
                            .resume_by_key::<GpkeAnkuendigungZuordnungLfWorkflow>(
                                inbound,
                                &key,
                                "gpke-ankuendigung-zuordnung-lf",
                                cmd,
                            )
                            .await;
                    }
                    let deadline = if *validation_passed {
                        let start = time::Date::parse(
                            process_date,
                            time::macros::format_description!("[year][month][day]"),
                        )
                        .map_err(|e| EngineError::Deserialization(format!("55607 DTM+92: {e}")))?;
                        let (due, _) = mako_fristen::meldung::generation_assignment_window(
                            received_at,
                            start,
                            mako_fristen::HolidayCalendar::BdewMaKo,
                        );
                        *answer_due = Some(due);
                        Some((mako_gpke::ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL, due))
                    } else {
                        None
                    };
                    // GPKE Teil 2 ch. 2.4.2.5, pp. 50–52 applies separately to each Tranche.
                    // processd uses the parent MaLo and the process ID for its answer.
                    let mut extra_keys = vec![key.as_str()];
                    if tx.tranche().is_some() {
                        extra_keys.push(malo);
                    }
                    self.spawn_or_resume_keyed::<GpkeAnkuendigungZuordnungLfWorkflow>(
                        inbound,
                        tx.tranche().unwrap_or(malo),
                        "gpke-ankuendigung-zuordnung-lf",
                        cmd,
                        &fv,
                        deadline.as_slice(),
                        &extra_keys,
                        Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-ankuendigung-zuordnung-lf",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GPKE Neuanlage (PIDs 55600, 55601) ────────────────────────────
            "gpke-neuanlage" => match pid {
                55600 | 55601 => {
                    let cmd = adapters::gpke_neuanlage_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // Business answer Frist: „spätester ÜZ ist 00:00 Uhr des
                    // 61. WT nach dem ÜT" (GPKE Teil 2 Kap. 2.2.2 Prozessschritte
                    // 2/3) — `E_0608` Prüfschritte 110/590 give the NB 60
                    // Werktage of *daily* re-identification before it may refuse
                    // a newly commissioned Marktlokation.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_guarded::<GpkeNeuanlageWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-neuanlage",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::neuanlage::NEUANLAGE_ANTWORT_WINDOW_LABEL,
                            process_due_at,
                        )],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-neuanlage",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            "gpke-abrechnungsdaten" => {
                let cmd = adapters::gpke_abrechnungsdaten_registry().dispatch(raw, &fv)?;
                self.receive_quality_document::<mako_gpke::GpkeAbrechnungsdatenWorkflow>(
                    inbound,
                    msg,
                    pid,
                    cmd,
                    mako_gpke::abrechnungsdaten::WORKFLOW_NAME,
                    mako_gpke::abrechnungsdaten::BEARBEITUNGSSTAND_WINDOW_LABEL,
                    &fv,
                )
                .await
            }
            "gpke-anfrage-bestellung" => {
                let cmd = adapters::gpke_anfrage_bestellung_registry().dispatch(raw, &fv)?;
                self.receive_quality_document::<GpkeAnfrageBestellungWorkflow>(
                    inbound,
                    msg,
                    pid,
                    cmd,
                    mako_gpke::anfrage_bestellung::WORKFLOW_NAME,
                    mako_gpke::anfrage_bestellung::ANFRAGE_WINDOW_LABEL,
                    &fv,
                )
                .await
            }
            // ── GPKE PARTIN Kommunikationsdaten (PIDs 37000–37006) ────────────
            "gpke-partin" => {
                if mako_gpke::partin::PARTIN_STROM_PIDS.contains(&pid) {
                    let cmd = adapters::gpke_partin_registry().dispatch(raw, &fv)?;
                    // Kommunikationsdaten describe the sending Marktpartner.
                    let malo_id = extract_sender_key(msg);
                    self.spawn_or_resume_guarded::<GpkePartinWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-partin",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-partin",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── GPKE Messwerte MSCONS (PIDs 13005, 13006, …) ─────────────────
            "gpke-messwerte" => {
                if mako_gpke::messwerte::MSCONS_PIDS.contains(&pid) {
                    let mut cmd = adapters::gpke_messwerte_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    if pid == 13027 {
                        use mako_gpke::konfiguration_aenderung::{WORKFLOW_NAME, issued_order_key};
                        let Some(((msb, recipient), order)) = adapters::message_parties(msg).zip(
                            crate::orchestrator::market_reference::header_order_reference(
                                msg, "AGI",
                            ),
                        ) else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "gpke-messwerte",
                                reason: "no_correlation_key",
                            });
                        };
                        let mako_gpke::MesswerteLieferungCommand::ReceiveMscons {
                            location_id,
                            reads,
                            validation_passed,
                            ..
                        } = &cmd;
                        if !*validation_passed
                            || reads.is_empty()
                            || !adapters::only_delivery_location(msg, location_id.as_str())
                        {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: "gpke-messwerte",
                                reason: "invalid_reading_delivery",
                            });
                        }
                        let key = issued_order_key(recipient, msb, order);
                        let mut owners = Vec::new();
                        for identity in self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &key)
                            .await?
                        {
                            if identity.workflow_id.name.as_ref() == WORKFLOW_NAME && Process::<mako_gpke::GpkeKonfigurationAenderungWorkflow,_>::from_identity(self.store.clone(),identity.clone()).state().await?.expects_backend_values(msb,recipient,location_id.as_str(),order) {
                                owners.push(identity);
                            }
                        }
                        if let Err(outcome) = response_identity(owners, WORKFLOW_NAME) {
                            return Ok(outcome);
                        }
                        let receipt =
                            match self.market_document_receipt(msg, "gpke-messwerte").await? {
                                Ok(receipt) => receipt,
                                Err(outcome) => return Ok(outcome),
                            };
                        return self
                            .spawn_or_resume_keyed::<GpkeMesswerteLieferungWorkflow>(
                                inbound,
                                &receipt.address,
                                "gpke-messwerte",
                                cmd,
                                &fv,
                                &[],
                                &[malo_id.as_str(), &receipt.contents],
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    let name = "gpke-messwerte";
                    let Some(number) = adapters::document_number(msg) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: name,
                            reason: "no_correlation_key",
                        });
                    };
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    let mako_gpke::MesswerteLieferungCommand::ReceiveMscons {
                        location_id,
                        validation_passed,
                        reads,
                        zaehlerstaende,
                        ..
                    } = &cmd;
                    let eligible = *validation_passed
                        && ((!zaehlerstaende.is_empty() && pid == 13017)
                            || (!reads.is_empty()
                                && (pid == 13016
                                    || (pid == 13019
                                        && rubo4e::identifiers::MaloId::new(
                                            location_id.as_str(),
                                        )
                                        .is_ok()))));
                    let cancellable = eligible
                        .then(|| {
                            crate::orchestrator::market_reference::reading_document(msg, number)
                        })
                        .flatten();
                    let complaint_evidence = if *validation_passed {
                        crate::orchestrator::metering_complaint::delivery_evidence(
                            msg,
                            mako_service::market_reference::Direction::Inbound,
                        )
                    } else {
                        Vec::new()
                    };
                    let mut keys = vec![receipt.contents.as_str()];
                    keys.extend(complaint_evidence.iter().map(String::as_str));
                    keys.extend(cancellable.as_deref());
                    if pid == 13006 {
                        let Some(original) =
                            crate::orchestrator::market_reference::header_order_reference(
                                msg, "ACW",
                            )
                        else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "no_correlation_key",
                            });
                        };
                        let Some(key) =
                            crate::orchestrator::market_reference::reading_document(msg, original)
                        else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "no_correlation_key",
                            });
                        };
                        let cancelled = format!("cancelled:{key}");
                        let lock = business_key_locks();
                        let _guard = lock.acquire(&cancelled).await;
                        let registry = self.store.as_process_registry();
                        let owners = registry.lookup_correlated(self.tenant_id, &key).await?;
                        let [owner] = owners.as_slice() else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: if owners.is_empty() {
                                    "process_not_found"
                                } else {
                                    "ambiguous_market_reference"
                                },
                            });
                        };
                        if !registry
                            .lookup_correlated(self.tenant_id, &cancelled)
                            .await?
                            .is_empty()
                        {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "original_already_cancelled",
                            });
                        }
                        if !*validation_passed {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "invalid_reading_delivery",
                            });
                        }
                        let point=match owner.workflow_id.name.as_ref() {
                            "gpke-messwerte"=>match Process::<GpkeMesswerteLieferungWorkflow,_>::from_identity(self.store.clone(),owner.clone()).state().await? {mako_gpke::messwerte::MesswerteLieferungState::ValidationPassed(d)=>Some(d.location_id),_=>None},
                            "gpke-datenabruf"=>match Process::<GpkeDatenabrufWorkflow,_>::from_identity(self.store.clone(),owner.clone()).state().await? {mako_gpke::datenabruf::DatenabrufState::DatenErhalten{anfrage}=>anfrage.malo,_=>None},
                            "geli-gas-mscons"=>match Process::<GeliGasMsconsWorkflow,_>::from_identity(self.store.clone(),owner.clone()).state().await? { mako_geli_gas::mscons::GasMsconsDatenState::Ordered{order,delivered:true}=>Some(MaLo::new(order.point)),mako_geli_gas::mscons::GasMsconsDatenState::ValidationPassed(d)=>Some(d.location_id),_=>None },
                            _=>None,
                        };
                        let Some(point) = point else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "invalid_reading_delivery",
                            });
                        };
                        let mako_gpke::MesswerteLieferungCommand::ReceiveMscons {
                            location_id,
                            cancellation,
                            ..
                        } = &mut cmd;
                        *location_id = point;
                        *cancellation = Some(mako_gpke::messwerte::CancelledDelivery {
                            process_id: owner.process_id,
                            document: original.into(),
                        });
                        keys.push(&cancelled);
                        return self
                            .spawn_or_resume_keyed::<GpkeMesswerteLieferungWorkflow>(
                                inbound,
                                &receipt.address,
                                name,
                                cmd,
                                &fv,
                                &[],
                                &keys,
                                Some(occupied_by_own_reference),
                            )
                            .await;
                    }
                    let advertises_reference = msg
                        .segments()
                        .iter()
                        .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AGI"));
                    let register_correction = pid == 13019
                        && (rubo4e::identifiers::MeloId::new(location_id.as_str()).is_ok()
                            || msg
                                .segments()
                                .iter()
                                .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AGK")));
                    if register_correction && !advertises_reference {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: name,
                            reason: "unverified_metering_original",
                        });
                    }
                    if advertises_reference {
                        let Some(((issuer, recipient), original)) = adapters::message_parties(msg)
                            .zip(
                                crate::orchestrator::market_reference::header_order_reference(
                                    msg, "AGI",
                                ),
                            )
                        else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "no_correlation_key",
                            });
                        };
                        let mako_gpke::MesswerteLieferungCommand::ReceiveMscons {
                            ref location_id,
                            ..
                        } = cmd;
                        if !adapters::only_delivery_location(msg, location_id.as_str()) {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: if location_id.as_str().is_empty()
                                    && msg.segments().iter().any(|s| {
                                        s.tag == "RFF" && s.component_str(0, 0) == Some("AGK")
                                    }) {
                                    "unverified_metering_original"
                                } else {
                                    "invalid_reading_delivery"
                                },
                            });
                        }
                        if pid == 13015 {
                            let key = mako_gpke::utilmd_transaction_key(
                                55218, issuer, recipient, original,
                            );
                            let owners = self
                                .store
                                .as_process_registry()
                                .lookup_correlated(self.tenant_id, &key)
                                .await?;
                            let identity = match response_identity(
                                owners,
                                mako_gpke::stammdatenaenderung::WORKFLOW_NAME,
                            ) {
                                Ok(id) => id,
                                Err(outcome) => return Ok(outcome),
                            };
                            let process=Process::<mako_gpke::GpkeStammdatenaenderungWorkflow,_>::from_identity(self.store.clone(),identity);
                            use mako_gpke::stammdatenaenderung::StammdatenState;
                            let source = match process.state().await? {
                                StammdatenState::ValidationPassed(d)
                                | StammdatenState::Beantwortet { data: d, .. } => d,
                                _ => {
                                    return Ok(IngestOutcome::Skipped {
                                        workflow_name: name,
                                        reason: "unverified_metering_original",
                                    });
                                }
                            };
                            if source.location_id.as_str() != location_id.as_str()
                                || !*validation_passed
                                || !matches!(msg,AnyMessage::Mscons(m) if m.bgm().is_some_and(|b|b.document_code=="Z27" && b.function.as_deref()==Some("9")))
                            {
                                return Ok(IngestOutcome::Skipped {
                                    workflow_name: name,
                                    reason: "invalid_reading_delivery",
                                });
                            }
                            let cancellation =
                                crate::orchestrator::market_reference::reading_document(
                                    msg, number,
                                );
                            keys.extend(cancellation.as_deref());
                            keys.push(location_id.as_str());
                            return self
                                .spawn_or_resume_keyed::<GpkeMesswerteLieferungWorkflow>(
                                    inbound,
                                    &receipt.address,
                                    name,
                                    cmd.clone(),
                                    &fv,
                                    &[],
                                    &keys,
                                    Some(occupied_by_own_reference),
                                )
                                .await;
                        }
                        let mut candidates = Vec::new();
                        for origin in [17102, 17113] {
                            let key = mako_service::market_reference::document_key(
                                origin, recipient, issuer, original,
                            );
                            let owners = self
                                .store
                                .as_process_registry()
                                .lookup_correlated(self.tenant_id, &key)
                                .await?;
                            candidates.extend(
                                owners
                                    .into_iter()
                                    .filter(|id| {
                                        id.workflow_id.name.as_ref()
                                            == mako_gpke::datenabruf::WORKFLOW_NAME
                                    })
                                    .map(|_| key.clone()),
                            );
                        }
                        if register_correction {
                            let Some(at) =
                                crate::orchestrator::metering_complaint::register_correction_end(
                                    msg,
                                )
                                .filter(|_| *validation_passed)
                            else {
                                return Ok(IngestOutcome::Skipped {
                                    workflow_name: name,
                                    reason: "invalid_reading_delivery",
                                });
                            };
                            let source = crate::orchestrator::metering_complaint::register_source(
                                issuer,
                                recipient,
                                original,
                                location_id.as_str(),
                                at,
                            );
                            let owners = self
                                .store
                                .as_process_registry()
                                .lookup_correlated(self.tenant_id, &source)
                                .await?;
                            if owners.len() != 1 || !candidates.is_empty() {
                                return Ok(IngestOutcome::Skipped {
                                    workflow_name: name,
                                    reason: if owners.is_empty() {
                                        "unverified_metering_original"
                                    } else {
                                        "ambiguous_market_reference"
                                    },
                                });
                            }
                            keys.push(location_id.as_str());
                            return self
                                .spawn_or_resume_keyed::<GpkeMesswerteLieferungWorkflow>(
                                    inbound,
                                    &receipt.address,
                                    name,
                                    cmd.clone(),
                                    &fv,
                                    &[],
                                    &keys,
                                    Some(occupied_by_own_reference),
                                )
                                .await;
                        }
                        let [key] = candidates.as_slice() else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: if candidates.is_empty() {
                                    "process_not_found"
                                } else {
                                    "ambiguous_market_reference"
                                },
                            });
                        };
                        let command = mako_gpke::DatenabrufCommand::ReceiveReadings {
                            original: original.into(),
                            recipient: recipient.into(),
                            document: number.into(),
                            values: Box::new(cmd.clone()),
                        };
                        keys.push(&receipt.address);
                        return self
                            .resume_by_key_indexing::<GpkeDatenabrufWorkflow>(
                                inbound,
                                key,
                                mako_gpke::datenabruf::WORKFLOW_NAME,
                                command,
                                &[],
                                &keys,
                            )
                            .await;
                    }
                    if pid == 13015 {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: name,
                            reason: "no_correlation_key",
                        });
                    }
                    if !malo_id.as_str().is_empty() {
                        keys.push(malo_id.as_str());
                    }
                    self.spawn_or_resume_keyed::<GpkeMesswerteLieferungWorkflow>(
                        inbound,
                        &receipt.address,
                        name,
                        cmd,
                        &fv,
                        &[],
                        &keys,
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-messwerte",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── GPKE UTILTS Konfigurationsdaten ───────────────────────────────
            "gpke-utilts" => {
                if mako_gpke::utilts::UTILTS_PIDS.contains(&pid) {
                    let cmd = adapters::gpke_utilts_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.spawn_or_resume_guarded::<GpkeUtiltsWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-utilts",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-utilts",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── Antwort auf Berechnungsformel (UTILTS 25010) ──────────────────
            // The MSB answers the NB's own 25001 and names it in `RFF+TN`;
            // resume only — a 25010 to a formula this NB never sent opens
            // nothing.
            "gpke-berechnungsformel" => {
                let cmd = adapters::gpke_berechnungsformel_registry().dispatch(raw, &fv)?;
                let mako_gpke::berechnungsformel::FormelCommand::ReceiveAntwort {
                    sender,
                    receiver,
                    reference,
                    ..
                } = &cmd
                else {
                    unreachable!("the adapter builds a formula response");
                };
                let key = mako_gpke::berechnungsformel::issued_formula_key(
                    receiver.as_str(),
                    sender.as_str(),
                    reference,
                );
                self.resume_by_key::<mako_gpke::berechnungsformel::GpkeBerechnungsformelWorkflow>(
                    inbound,
                    &key,
                    "gpke-berechnungsformel",
                    cmd,
                )
                .await
            }
            // ── GPKE Datenabruf ORDRSP/Ablehnung ──────────────────────────────
            // This side sent the ORDERS 17004/17102/17113; the only inbound
            // message is the MSB's rejection ORDRSP 19007/19102/19114. It
            // carries no LOC and names the ORDERS by its `BGM` DE 1004 in
            // `SG1 RFF+ON` (ORDRSP AHB 1.1b, Hinweis [519] / [529]) — the key
            // the requesting process runs under. Resume only; never spawn.
            "gpke-datenabruf" => {
                if mako_gpke::datenabruf::ORDRSP_ABLEHNUNG_PIDS.contains(&pid) {
                    let cmd = adapters::gpke_datenabruf_registry().dispatch(raw, &fv)?;
                    let original_pid = match pid {
                        19007 => 17004,
                        19102 => 17102,
                        19114 => 17113,
                        _ => unreachable!("checked Datenabruf rejection PID"),
                    };
                    let Some(order_ref) =
                        crate::orchestrator::market_reference::header_order_reference(msg, "ON")
                            .and_then(|number| {
                                crate::orchestrator::market_reference::answered_order_key(
                                    msg,
                                    original_pid,
                                    number,
                                )
                            })
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-datenabruf",
                            reason: "no_correlation_key",
                        });
                    };
                    let name = "gpke-datenabruf";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.resume_by_key_indexing::<GpkeDatenabrufWorkflow>(
                        inbound,
                        &order_ref,
                        name,
                        cmd,
                        &[],
                        &[&receipt.address, &receipt.contents],
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-datenabruf",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── GPKE Datenabruf — MSB side (ORDERS 17004 / 17102 / 17113) ────
            // The MSB receives the Anfrage and owes the values or an Ablehnung.
            // Each Anfrage is its own process, keyed by the sender and the
            // ORDERS' Dokumentennummer the Ablehnung will echo; indexed under the
            // Lokation too, so a lookup by it finds the process. Each opens the
            // window its row of `mako_fristen::antwort` publishes: 17102 the
            // answer (GPKE Teil 4 Kap. 3.2 Nr. 4), 17004 / 17113 the Ablehnung
            // (WiM Strom Teil 2 Kap. 2.6.3 / 2.7.3 Nr. 2).
            "gpke-datenabruf-msb" => {
                if mako_gpke::datenabruf_msb::ORDERS_PIDS.contains(&pid) {
                    let cmd = adapters::gpke_datenabruf_msb_registry().dispatch(raw, &fv)?;
                    let mako_gpke::DatenabrufMsbCommand::ReceiveAnfrage { anfrage, .. } = &cmd
                    else {
                        unreachable!("the adapter builds ReceiveAnfrage");
                    };
                    let key = mako_gpke::datenabruf_msb::anfrage_key(
                        anfrage.anfragender.as_str(),
                        &anfrage.dokumentennummer,
                    );
                    let lokation = anfrage.lokation_id.clone();
                    let frist: Vec<(&'static str, time::OffsetDateTime)> =
                        mako_gpke::datenabruf_msb::antwortfrist(pid, received_at)
                            .into_iter()
                            .collect();
                    let extra: Vec<&str> = [lokation.as_str()]
                        .into_iter()
                        .filter(|l| !l.is_empty())
                        .collect();
                    let name = mako_gpke::datenabruf_msb::WORKFLOW_NAME;
                    if pid == 17113 {
                        if !matches!(
                            &cmd,
                            mako_gpke::DatenabrufMsbCommand::ReceiveAnfrage {
                                validation_passed: true,
                                ..
                            }
                        ) {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "unverified_metering_original",
                            });
                        }
                        let Some(complaint) = crate::orchestrator::metering_complaint::parse(msg)
                        else {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "unverified_metering_original",
                            });
                        };
                        if !crate::orchestrator::metering_complaint::has_original(
                            &self.store,
                            self.tenant_id,
                            &complaint,
                            mako_service::market_reference::Direction::Outbound,
                        )
                        .await?
                        {
                            return Ok(IngestOutcome::Skipped {
                                workflow_name: name,
                                reason: "unverified_metering_original",
                            });
                        }
                    }
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(r) => r,
                        Err(outcome) => return Ok(outcome),
                    };
                    let mut correlated = extra;
                    correlated.extend([key.as_str(), receipt.contents.as_str()]);
                    self.spawn_or_resume_keyed::<GpkeDatenabrufMsbWorkflow>(
                        inbound,
                        &receipt.address,
                        name,
                        cmd,
                        &fv,
                        &frist,
                        &correlated,
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-datenabruf-msb",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── GPKE Sperrung — MSB side (ORDERS 17116) ──────────────────────
            // The NB's Anfrage Sperrung. „spätester ÜT ist der 3. WT nach dem ÜT
            // von Nr. 3", and a lapse counts as Zustimmung (GPKE Teil 2 Kap.
            // 3.5.1.2 Nr. 4) — the 17116 row of `mako_fristen::antwort`. Its own
            // workflow name, so a deployment that is NB as well never resumes
            // its own Sperrauftrag on the same MaLo.
            "gpke-sperrung-msb" => match pid {
                mako_gpke::sperrung_msb::ANFRAGE_PID => {
                    let cmd = adapters::gpke_sperrung_msb_registry().dispatch(raw, &fv)?;
                    let mako_gpke::sperrung_msb::SperrungMsbCommand::ReceiveAnfrage {
                        anfrage, ..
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
                            workflow_name: "gpke-sperrung-msb",
                            reason: "no_correlation_key",
                        });
                    }
                    let location = anfrage.malo.as_str().to_owned();
                    let _guard = self.key_locks.acquire(&location).await;
                    let frist: Vec<(&'static str, time::OffsetDateTime)> =
                        mako_gpke::sperrung_msb::antwortfrist(received_at)
                            .map(|due| (mako_gpke::sperrung_msb::ANTWORT_WINDOW_LABEL, due))
                            .into_iter()
                            .collect();
                    self.spawn_or_resume_keyed::<GpkeSperrungMsbWorkflow>(
                        inbound,
                        &reference.key(""),
                        "gpke-sperrung-msb",
                        cmd,
                        &fv,
                        &frist,
                        &[&location],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                39001 => {
                    let key = received_suspension_key(msg, pid).unwrap_or_default();
                    let cmd = mako_gpke::sperrung_msb::SperrungMsbCommand::ReceiveCancellation {
                        message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                    };
                    self.resume_by_key::<mako_gpke::sperrung_msb::GpkeSperrungMsbWorkflow>(
                        inbound,
                        &key,
                        "gpke-sperrung-msb",
                        cmd,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-sperrung-msb",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GPKE Geschäftsdatenanfrage (GPKE Teil 4 Kap. 3) ───────────────
            // The NB opens the ORDERS. Replies reverse its NAD parties and quote
            // its BGM number in RFF+AAV or RFF+ON.
            "gpke-geschaeftsdatenanfrage" => {
                let cmd = adapters::gpke_geschaeftsdatenanfrage_registry().dispatch(raw, &fv)?;
                let key = adapters::gda_process_key(msg);
                if pid == mako_gpke::GDA_ANFRAGE_PID.as_u32() {
                    // „Unverzüglich, jedoch spätester ÜZ ist 1 WT nach dem ÜZ von
                    // Nr. 1" (GPKE Teil 4 Kap. 3.2 Nr. 2), read from
                    // `mako_fristen::antwort`.
                    let process_due_at = antwort_due_at(pid, received_at);
                    self.spawn_or_resume_guarded::<GpkeGeschaeftsdatenanfrageWorkflow>(
                        inbound,
                        &key,
                        "gpke-geschaeftsdatenanfrage",
                        cmd,
                        &fv,
                        &[(mako_gpke::GDA_ANTWORT_WINDOW_LABEL, process_due_at)],
                        occupied_by_own_reference,
                    )
                    .await
                } else {
                    // An answer resumes the Anfrage this party sent; with none on
                    // the key it is refused (`process_not_found`), never spawned.
                    self.resume_by_key::<GpkeGeschaeftsdatenanfrageWorkflow>(
                        inbound,
                        &key,
                        "gpke-geschaeftsdatenanfrage",
                        cmd,
                    )
                    .await
                }
            }
            // ── GPKE Teil 3 Konfigurationsänderung ────────────────────────────
            // The PID distinguishes orders sharing parties and a document number.
            // Keep the broader document index for answer selection.
            "gpke-konfiguration-aenderung"
                if mako_gpke::konfiguration_aenderung::ist_auftrag(pid) =>
            {
                let mut cmd = adapters::gpke_konfiguration_auftrag_registry().dispatch(raw, &fv)?;
                let mako_gpke::KonfigurationAenderungCommand::ReceiveAuftrag { auftrag, .. } =
                    &mut cmd
                else {
                    unreachable!("the adapter builds ReceiveAuftrag");
                };
                let (Some((sender, receiver)), Some(number)) = (
                    adapters::message_parties(msg),
                    adapters::document_number(msg),
                ) else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-konfiguration-aenderung",
                        reason: "no_correlation_key",
                    });
                };
                if pid == 17131 {
                    let Some((location, backend_values)) =
                        crate::orchestrator::market_reference::configuration_offer_terms(
                            &self.store,
                            self.tenant_id,
                            msg,
                            mako_service::market_reference::Direction::Outbound,
                        )
                        .await?
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "gpke-konfiguration-aenderung",
                            reason: "process_not_found",
                        });
                    };
                    auftrag.lokation = Some(location);
                    auftrag.backend_values = backend_values;
                }
                let name = mako_gpke::KONFIGURATION_AENDERUNG_WORKFLOW_NAME;
                let receipt = match self.market_document_receipt(msg, name).await? {
                    Ok(receipt) => receipt,
                    Err(outcome) => return Ok(outcome),
                };
                let key = mako_gpke::konfiguration_aenderung::auftrag_key(sender, receiver, number);
                let mut extra = vec![key.as_str(), receipt.contents.as_str()];
                let location = auftrag.lokation.clone();
                extra.extend(location.as_deref().filter(|l| !l.is_empty()));
                let frist: Vec<(&'static str, time::OffsetDateTime)> =
                    mako_gpke::konfiguration_aenderung::eingang_antwortfrist(pid, received_at)
                        .map(|due| {
                            (
                                mako_gpke::konfiguration_aenderung::EINGANG_WINDOW_LABEL,
                                due,
                            )
                        })
                        .into_iter()
                        .collect();
                self.spawn_or_resume_keyed::<GpkeKonfigurationAenderungWorkflow>(
                    inbound,
                    &receipt.address,
                    name,
                    cmd,
                    &fv,
                    &frist,
                    &extra,
                    Some(occupied_by_own_reference),
                )
                .await
            }
            "gpke-konfiguration-aenderung" => {
                let Some(key) = adapters::configuration_order_reply_key(msg) else {
                    return Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-konfiguration-aenderung",
                        reason: "no_correlation_key",
                    });
                };
                let cmd = adapters::gpke_konfiguration_aenderung_registry().dispatch(raw, &fv)?;
                self.resume_by_key::<GpkeKonfigurationAenderungWorkflow>(
                    inbound,
                    &key,
                    "gpke-konfiguration-aenderung",
                    cmd,
                )
                .await
            }
            wf_name => unknown_workflow_skip(wf_name, pid),
        }
    }
    /// E03 refers to an issued change. Z88 is an independently addressed clearing request.
    #[expect(
        clippy::too_many_arguments,
        reason = "the two quality workflows supply their own command and deadline label"
    )]
    async fn receive_quality_document<W: Workflow>(
        &self,
        inbound: Inbound<'_>,
        msg: &AnyMessage,
        pid: u32,
        command: W::Command,
        name: &'static str,
        window: &'static str,
        fv: &FormatVersion,
    ) -> Result<IngestOutcome, EngineError>
    where
        W::Command: Clone,
        W::State: serde::Serialize,
    {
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
        if tx.vorgangsnummer().is_none_or(|id| id.trim().is_empty()) {
            return Ok(missing);
        }
        let receipt = match self.market_document_receipt(msg, name).await? {
            Ok(r) => r,
            Err(outcome) => return Ok(outcome),
        };
        let location = extract_malo_from_msg(msg);
        let mut keys = vec![receipt.contents.as_str()];
        if !location.as_str().is_empty() {
            keys.push(location.as_str());
        }
        match u.bgm().map(|b| b.document_code.as_ref()) {
            Some("E03") => {
                let key = addressed_reply_key(msg, "E03", |sender, receiver, tx| {
                    mako_gpke::utilmd_transaction_key(pid, sender, receiver, tx)
                });
                let key = if pid == 55555 {
                    let Some(confirmation) =
                        crate::orchestrator::market_reference::individual_order_key(u, &key)
                    else {
                        return Ok(missing);
                    };
                    confirmation
                } else {
                    key
                };
                keys.push(&receipt.address);
                let due = antwort_due_at(pid, inbound.received_at);
                self.resume_by_key_indexing::<W>(
                    inbound,
                    &key,
                    name,
                    command,
                    &[(window, due)],
                    &keys,
                )
                .await
            }
            Some("Z88")
                if !msg
                    .segments()
                    .iter()
                    .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("TN")) =>
            {
                let due = if pid == 55555 {
                    mako_fristen::deadline_at_werktage(
                        inbound.received_at,
                        mako_fristen::antwort::STAMMDATEN_BESTELLUNG_WERKTAGE,
                        mako_fristen::HolidayCalendar::BdewMaKo,
                    )
                } else {
                    antwort_due_at(pid, inbound.received_at)
                };
                self.spawn_or_resume_keyed::<W>(
                    inbound,
                    &receipt.address,
                    name,
                    command,
                    fv,
                    &[(window, due)],
                    &keys,
                    Some(occupied_by_own_reference),
                )
                .await
            }
            _ => Ok(missing),
        }
    }
}

/// The one original `SG6 RFF+TN` on a single-transaction UTILMD answer.
fn referenz_vorgangsnummer(msg: &AnyMessage) -> &str {
    let AnyMessage::Utilmd(message) = msg else {
        return "";
    };
    adapters::original_utilmd_transaction(message).unwrap_or_default()
}

impl EdifactIngestDispatcher {
    /// Resolve a physically received answer even when its original inquiry has already expired.
    pub(crate) async fn inquiry_owner(
        &self,
        msg: &AnyMessage,
        from: &str,
        to: &str,
    ) -> Result<Option<ProcessId>, EngineError> {
        if adapters::message_parties(msg) != Some((from, to)) {
            return Ok(None);
        }
        let key = addressed_reply_key(msg, "E02", mako_gpke::beendigung_zuordnung::antwort_key);
        if key.is_empty() {
            return Ok(None);
        }
        let matches = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant_id, &key)
            .await?;
        Ok(response_identity(matches, "gpke-beendigung-zuordnung")
            .ok()
            .map(|identity| identity.process_id))
    }
}

/// A reply echoes the original SG4 IDE in its sole SG6 RFF+TN and reverses the parties.
fn addressed_reply_key(
    msg: &AnyMessage,
    category: &str,
    key: impl FnOnce(&str, &str, &str) -> String,
) -> String {
    let AnyMessage::Utilmd(u) = msg else {
        return String::new();
    };
    if u.bgm().is_none_or(|bgm| bgm.document_code != category) {
        return String::new();
    }
    let Some((sender, receiver)) = adapters::message_parties(msg) else {
        return String::new();
    };
    let reference = referenz_vorgangsnummer(msg);
    if reference.trim().is_empty() {
        return String::new();
    }
    key(receiver, sender, reference)
}

#[cfg(test)]
mod master_data_reply_tests {
    use super::*;
    use mako_gpke::stammdatenaenderung::{RUECKMELDUNG_ROUTED_ELSEWHERE, STAMMDATEN_PAIRS};

    #[test]
    fn each_strom_quality_response_names_its_issued_change() {
        let local = "9900357000004";
        let peer = "9900555000005";
        let registry = edi_energy::ReleaseRegistry::global();
        for &(change, reply, _) in STAMMDATEN_PAIRS {
            if RUECKMELDUNG_ROUTED_ELSEWHERE
                .iter()
                .any(|&(p, _)| p == reply)
            {
                continue;
            }
            let profile = registry
                .profiles_for(edi_energy::MessageType::Utilmd)
                .filter(|p| p.anwendungsfall(reply).is_some())
                .max_by_key(|p| p.valid_from())
                .unwrap();
            let wire = profile
                .skeleton_interchange(
                    profile.anwendungsfall(reply).unwrap(),
                    &edi_energy::profile::SkeletonParties {
                        sender: peer.to_owned(),
                        receiver: local.to_owned(),
                    },
                )
                .unwrap();
            let wire = String::from_utf8(wire).unwrap();
            let set = |wire: &str, segment: &str, value: &str| {
                let (head, rest) = wire
                    .split_once(segment)
                    .unwrap_or_else(|| panic!("{change}/{reply} lacks {segment}: {wire}"));
                let (_, tail) = rest.split_once('\'').unwrap();
                format!("{head}{segment}{value}'{tail}")
            };
            let transaction = format!("CHANGE-{change}");
            let tree = if reply == 55692 {
                "E_0408".to_owned()
            } else {
                crate::edifact_renderer::column_fixed_codeliste(profile.release(), reply)
                    .unwrap_or_else(|| panic!("{change}/{reply} needs a decision tree"))
            };
            let wire = set(&wire, "RFF+TN:", &transaction);
            let decision = format!("STS+E01++A01:{tree}'");
            let wire = if wire.contains("STS+E01++") {
                set(&wire, "STS+E01++", &format!("A01:{tree}"))
            } else {
                let (head, after) = wire.split_once("STS+7").unwrap();
                let (reason, tail) = after.split_once('\'').unwrap();
                format!("{head}STS+7{reason}'{decision}{tail}")
            };
            let fv = FormatVersion::parse("FV2026-10-01").unwrap();
            let parse = |wire: &str| edi_energy::parse(wire.as_bytes()).unwrap();
            let key = |msg: &AnyMessage| {
                addressed_reply_key(msg, "E03", |sender, receiver, tx| {
                    mako_gpke::utilmd_transaction_key(reply, sender, receiver, tx)
                })
            };
            let original = mako_gpke::utilmd_transaction_key(reply, local, peer, &transaction);
            let mut valid = parse(&wire);
            assert_eq!(key(&valid), original, "{change}/{reply}");
            let adapter =
                adapters::gpke_stammdaten_registry(time::macros::datetime!(2026-10-01 09:00 UTC));
            if reply == 55692 {
                let parties = |role: &str| {
                    edi_energy::profile::PartnerContext::from_roles(
                        Some(role.into()),
                        Some("NB".into()),
                    )
                };
                assert!(adapter.dispatch(&valid, &fv).is_err());
                for (role, expected) in [("MSB", "E_0409"), ("ÜNB", "E_0572")] {
                    valid.set_partner_context(parties(role));
                    assert!(adapter.dispatch(&valid, &fv).is_err());
                    let mut matching = parse(&wire.replace(&tree, expected));
                    matching.set_partner_context(parties(role));
                    assert!(
                        adapter.dispatch(&matching, &fv).is_ok(),
                        "{role}/{expected}"
                    );
                }
                valid.set_partner_context(parties("LF"));
            }
            assert!(
                adapter.dispatch(&valid, &fv).is_ok(),
                "{change}/{reply} {tree}"
            );
            assert!(
                adapter
                    .dispatch(&parse(&wire.replace(&tree, "E_1001")), &fv)
                    .is_err(),
                "{change}/{reply} wrong tree"
            );
            let misplaced = wire
                .replace(&decision, "")
                .replace("UNT+", &format!("{decision}UNT+"));
            assert!(
                adapter.dispatch(&parse(&misplaced), &fv).is_err(),
                "{change}/{reply} misplaced status"
            );
            for other in [
                wire.replace("RFF+TN:", "RFF+ACW:"),
                wire.replace(peer, "9908888000001"),
                wire.replace(local, "9908888000001"),
                wire.replace(&transaction, "WRONG"),
            ] {
                assert_ne!(key(&parse(&other)), original, "{change}/{reply}");
            }
        }
    }
}
