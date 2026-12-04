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
        let raw: &dyn Any = msg;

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
                // IFTSTA Vollzugs-/Statusmeldung (21024–21028, 21033, 21035, 21045,
                // 21047) — the NB reports the supplier change's completion status.
                // Informational; resume the process by MaLo (IFTSTA carries it in
                // the single LOC per the AHB profile) and record it for audit.
                p if mako_gpke::IFTSTA_VOLLZUGS_PIDS.contains(&p) => {
                    let cmd = adapters::gpke_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<GpkeSupplierChangeWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-supplier-change",
                        cmd,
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
                    let first = u.transactions().first();
                    // Nr. 3, the NB's Beendigung (`BGM+Z90`), resumes the
                    // Ankündigung its `SG6 RFF+TN` names — never a spawn: it
                    // ends a Vorgang, it does not open one.
                    if let mako_gpke::LfAbmeldungCommand::ReceiveBeendigung {
                        referenz_vorgangsnummer,
                        ..
                    } = &cmd
                    {
                        let key = if referenz_vorgangsnummer.is_empty() {
                            String::new()
                        } else {
                            mako_gpke::lf_abmeldung::vorgang_key(referenz_vorgangsnummer)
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
                    let vorgang = first
                        .and_then(|t| t.vorgangsnummer())
                        .map(mako_gpke::lf_abmeldung::vorgang_key);
                    let extra: Vec<&str> = vorgang.iter().map(String::as_str).collect();
                    self.spawn_or_resume_keyed::<GpkeLfAbmeldungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-lf-abmeldung",
                        cmd,
                        &fv,
                        &[(mako_gpke::LF_ABMELDUNG_ANTWORT_WINDOW_LABEL, process_due_at)],
                        &extra,
                        Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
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
                    let referenz = match msg {
                        AnyMessage::Utilmd(u) => u
                            .transactions()
                            .first()
                            .and_then(|t| {
                                t.references.iter().find(|r| {
                                    r.qualifier
                                        == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER
                                })
                            })
                            .and_then(|r| r.reference.as_deref())
                            .unwrap_or_default(),
                        _ => "",
                    };
                    let key = if referenz.is_empty() {
                        String::new()
                    } else {
                        mako_gpke::nb_lieferende::nb_vorgang_key(
                            msg.nad_receiver().unwrap_or_default(),
                            msg.nad_sender().unwrap_or_default(),
                            referenz,
                        )
                    };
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
                        let cmd = adapters::gpke_beendigung_zuordnung_antwort_registry()
                            .dispatch(raw, &fv)?;
                        let AnyMessage::Utilmd(message) = msg else {
                            return Err(EngineError::Deserialization(
                                "expected a UTILMD inquiry reply".into(),
                            ));
                        };
                        let [transaction] = message.transactions() else {
                            return Err(EngineError::Deserialization(
                                "expected one inquiry reply transaction".into(),
                            ));
                        };
                        let mut references = transaction.references.iter().filter(|r| {
                            r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER
                        });
                        let reference = references
                            .next()
                            .and_then(|r| r.reference.as_deref())
                            .filter(|r| !r.trim().is_empty() && references.next().is_none())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "the reply requires exactly one 55010 reference".into(),
                                )
                            })?;
                        let nb = message
                            .receiver()
                            .and_then(|p| p.party_id.as_deref())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "the reply requires the NB recipient".into(),
                                )
                            })?;
                        let lfa = message
                            .sender()
                            .and_then(|p| p.party_id.as_deref())
                            .ok_or_else(|| {
                                EngineError::Deserialization(
                                    "the reply requires the LF sender".into(),
                                )
                            })?;
                        let key = mako_gpke::beendigung_zuordnung::antwort_key(nb, lfa, reference);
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
                    let malo_id = extract_malo_from_msg(msg);
                    self.spawn_or_resume_guarded::<mako_gpke::GpkeEogWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-eog",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                55014 | 55015 => {
                    let cmd = adapters::gpke_eog_registry(received_at).dispatch(raw, &fv)?;
                    let referenz = match msg {
                        AnyMessage::Utilmd(u) => u
                            .transactions()
                            .first()
                            .and_then(|t| {
                                t.references.iter().find(|r| {
                                    r.qualifier
                                        == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER
                                })
                            })
                            .and_then(|r| r.reference.as_deref())
                            .unwrap_or_default(),
                        _ => "",
                    };
                    let key = if referenz.is_empty() {
                        String::new()
                    } else {
                        mako_gpke::eog_nb_vorgang_key(referenz)
                    };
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
                    let cmd = adapters::gpke_stammdaten_registry(received_at).dispatch(raw, &fv)?;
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
                    let cmd = adapters::gpke_stammdaten_registry(received_at).dispatch(raw, &fv)?;
                    self.resume_by_key::<mako_gpke::GpkeStammdatenaenderungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-stammdatenaenderung",
                        cmd,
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
                55002 | 55003 | 55004 | 55005 | 55006 | 55017 | 55018 | 55078 | 55080 => {
                    let cmd = adapters::gpke_lf_anmeldung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<GpkeLfAnmeldungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-lf-anmeldung",
                        cmd,
                    )
                    .await
                }
                // The NB's answer to the LF's Anmeldung neue Marktlokation —
                // resume under the Anmeldung's Vorgangsnummer, which the answer
                // restates in `SG6 RFF+TN` (Muss on 55602–55605, UTILMD AHB
                // Strom 2.2 S. 99, 114). The Marktlokation is no key: the
                // Anmeldung named it only „Wenn bekannt" ([165]). The one a
                // Bestätigung names becomes a key of the process.
                55602..=55605 => {
                    let cmd = adapters::gpke_lf_neuanlage_antwort_registry().dispatch(raw, &fv)?;
                    let referenz = referenz_vorgangsnummer(msg);
                    let key = if referenz.is_empty() {
                        String::new()
                    } else {
                        mako_gpke::neuanlage_vorgang_key(referenz)
                    };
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
            // ── GPKE Allokationsliste — LF side ──────────────────────────────
            // PIDs 19110/19115: NB rejects the LF's ORDERS request — resume.
            // PID 13014: NB sends MSCONS data for Strom bilanzierte Menge — resume.
            //   Note: PID 13013 (Gas Allokationsliste, Gas-only) is registered by
            //   GaBiGasModule → "gabi-gas-mmma" and handled in that arm below.
            //
            // Note: ORDERS 17110 (LF → NB) and 17114 (NB → ÜNB, published by
            // ORDERS fv20260401 and dropped by fv20261001) are this side's own
            // Anforderungen. An inbound 17110 reaches the GNB's
            // `gabi-gas-mmma`; 17114 is registered without an inbound handler,
            // its receiver (the ÜNB) listed in `SEND_ONLY_PIDS`.
            "gpke-allokationsliste" => match pid {
                19110 | 19115 => {
                    let cmd =
                        adapters::gpke_allokationsliste_ordrsp_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<GpkeAllokationslisteWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-allokationsliste",
                        cmd,
                    )
                    .await
                }
                13014 => {
                    let cmd =
                        adapters::gpke_allokationsliste_mscons_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<GpkeAllokationslisteWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-allokationsliste",
                        cmd,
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
                    let invoice_ref =
                        rechnungsempfaenger_key(&extract_invoice_ref_from_invoic(msg));
                    let due_at = zahlungsziel_due(msg, pid)?;
                    self.spawn_or_resume_guarded::<GpkeAbrechnungWorkflow>(
                        inbound,
                        &invoice_ref,
                        "gpke-abrechnung",
                        cmd,
                        &fv,
                        &[(mako_gpke::ABRECHNUNG_WINDOW_LABEL, due_at)],
                        occupied_by_own_reference,
                    )
                    .await
                }
                33001..=33004 => {
                    // REMADV from payer — resume the invoicer-side billing process.
                    let cmd = adapters::gpke_abrechnung_remadv_registry().dispatch(raw, &fv)?;
                    let invoice_ref = rechnungssteller_key(&extract_invoice_ref_from_remadv(msg));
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
                    let invoice_ref =
                        rechnungsempfaenger_key(&extract_invoice_ref_from_comdis(msg));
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
                    let malo_id = extract_malo_from_msg(msg);
                    // No published window for the UTILMD Stornierung — the
                    // fallback is an operating convention, not a citation.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_guarded::<GpkeStornierungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-stornierung",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::STORNIERUNG_GPKE_ANTWORT_WINDOW_LABEL,
                            process_due_at,
                        )],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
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
                        .filter(|v| rubo4e::identifiers::BilanzkreisId::new(v).is_ok())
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
            // ── GPKE Abrechnungsdaten (PIDs 55156/55220/55673 from the LF,
            // 55614/55675 from the ÜNB) ───────────────────────────────────────
            "gpke-abrechnungsdaten" => match pid {
                55156 | 55220 | 55673 | 55614 | 55675 => {
                    let cmd = adapters::gpke_abrechnungsdaten_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // „2. Werktag nach dem ÜT" (GPKE Teil 2 Kap. 3.1.1.2 /
                    // 3.1.2.2 / 3.1.3.2) — a business Frist, longer than the
                    // APERAK window that runs beside it.
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_guarded::<mako_gpke::GpkeAbrechnungsdatenWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-abrechnungsdaten",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::abrechnungsdaten::BEARBEITUNGSSTAND_WINDOW_LABEL,
                            process_due_at,
                        )],
                        |s| !s.is_terminal(),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-abrechnungsdaten",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── GPKE Anfrage / Bestellung (PID 55555) ─────────────────────────
            "gpke-anfrage-bestellung" => match pid {
                55555 => {
                    let cmd = adapters::gpke_anfrage_bestellung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    let received = received_at;
                    let process_due_at = antwort_due_at(pid, received);
                    self.spawn_or_resume_guarded::<GpkeAnfrageBestellungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-anfrage-bestellung",
                        cmd,
                        &fv,
                        &[(
                            mako_gpke::anfrage_bestellung::ANFRAGE_WINDOW_LABEL,
                            process_due_at,
                        )],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "gpke-anfrage-bestellung",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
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
                    let cmd = adapters::gpke_messwerte_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    // A 13027 „Werte nach Typ 2" is also the ESA's own signal
                    // that its subscription has started delivering. UC 4.1 Nr. 5
                    // admits a Stornierung only while it has not, so without
                    // this the ESA-side window never closes and the ESA can send
                    // a 39002 the MSB has to refuse (`E_0257` `A02`).
                    //
                    // Best-effort and separate from storage: the values are
                    // stored either way, and a delivery for which this
                    // deployment holds no ESA process is simply not ours to
                    // mark. `SG1 RFF+AGI` names the ORDERS the ESA indexed its
                    // process under (MSCONS AHB 3.2 Kap. 11.2 hint [574]).
                    if pid == 13027 {
                        let key = esa_korrelation_key(msg, pid);
                        if !key.is_empty() {
                            // A *miss* is legitimate and `resume_by_key` already
                            // reports it as `Skipped` — this deployment may hold
                            // no ESA process for the delivery. An `Err` is a
                            // different thing: the process was found and the
                            // command could not be applied, so an ESA order
                            // stays open with its Lieferung unmarked. Both
                            // looked like nothing happened.
                            if let Err(e) = self
                                .resume_by_key::<mako_wim::esa_wertebestellung::EsaWertebestellungWorkflow>(inbound,
                                    &key,
                                    mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                                    mako_wim::esa_wertebestellung::EsaWertebestellungCommand::MarkLieferungBegonnen,
                                )
                                .await
                            {
                                tracing::warn!(
                                    %key,
                                    error = %e,
                                    "ingest dispatcher: ESA Wertebestellung not marked as begun \
                                     — the values are stored, but the ESA process still shows \
                                     the Lieferung outstanding",
                                );
                            }
                        }
                    }
                    // No deadline for pure data delivery.
                    self.spawn_or_resume_guarded::<GpkeMesswerteLieferungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-messwerte",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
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
                let key = adapters::berechnungsformel_referenz(msg).unwrap_or_default();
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
                    let order_ref = extract_order_ref_from_msg(msg);
                    self.resume_by_key::<GpkeDatenabrufWorkflow>(
                        inbound,
                        &order_ref,
                        "gpke-datenabruf",
                        cmd,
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
                    self.spawn_or_resume_keyed::<GpkeDatenabrufMsbWorkflow>(
                        inbound,
                        &key,
                        "gpke-datenabruf-msb",
                        cmd,
                        &fv,
                        &frist,
                        &extra,
                        Some(|s| !s.is_terminal()),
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
            // Receiving side: an ORDERS opens the recipient's process under the
            // sender and its BGM DE 1004 (`konfiguration_aenderung::auftrag_key`),
            // which the answer's SG1 RFF+ON echoes, indexed under the Lokation
            // too; a 17120 opens the NB's 1-WT window (GPKE Teil 3 Kap. 1.3.2.2
            // Nr. 2). Requesting side: the ORDRSP / IFTSTA answers resume.
            "gpke-konfiguration-aenderung"
                if mako_gpke::konfiguration_aenderung::ist_auftrag(pid) =>
            {
                let cmd = adapters::gpke_konfiguration_auftrag_registry().dispatch(raw, &fv)?;
                let mako_gpke::KonfigurationAenderungCommand::ReceiveAuftrag { auftrag, .. } = &cmd
                else {
                    unreachable!("the adapter builds ReceiveAuftrag");
                };
                let key = if auftrag.dokumentennummer.is_empty() {
                    String::new()
                } else {
                    mako_gpke::konfiguration_aenderung::auftrag_key(
                        auftrag.absender.as_str(),
                        &auftrag.dokumentennummer,
                    )
                };
                let lokation = auftrag.lokation.clone().unwrap_or_default();
                let extra: Vec<&str> = [lokation.as_str()]
                    .into_iter()
                    .filter(|l| !l.is_empty())
                    .collect();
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
                    &key,
                    "gpke-konfiguration-aenderung",
                    cmd,
                    &fv,
                    &frist,
                    &extra,
                    Some(|s| !s.is_terminal()),
                )
                .await
            }
            "gpke-konfiguration-aenderung" => {
                // ORDRSP responses (17102/17113) and IFTSTA Bestellungsantwort/
                // -beendigung (21043/21044) both resume the process by MaLo.
                if mako_gpke::konfiguration_aenderung::ORDRSP_PIDS.contains(&pid)
                    || mako_gpke::konfiguration_aenderung::IFTSTA_PIDS.contains(&pid)
                {
                    let cmd =
                        adapters::gpke_konfiguration_aenderung_registry().dispatch(raw, &fv)?;
                    let malo_id = extract_malo_from_msg(msg);
                    self.resume_by_key::<GpkeKonfigurationAenderungWorkflow>(
                        inbound,
                        malo_id.as_str(),
                        "gpke-konfiguration-aenderung",
                        cmd,
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "gpke-konfiguration-aenderung",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            wf_name => unknown_workflow_skip(wf_name, pid),
        }
    }
}

/// The `SG6 RFF+TN` Referenz Vorgangsnummer of a UTILMD's first Vorgang — the
/// request's `SG4 IDE+24` an answer restates; empty when it carries none.
fn referenz_vorgangsnummer(msg: &AnyMessage) -> &str {
    match msg {
        AnyMessage::Utilmd(u) => u
            .transactions()
            .first()
            .and_then(|t| {
                t.references
                    .iter()
                    .find(|r| r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER)
            })
            .and_then(|r| r.reference.as_deref())
            .unwrap_or_default(),
        _ => "",
    }
}
