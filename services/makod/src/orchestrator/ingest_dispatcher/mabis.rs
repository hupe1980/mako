//! MaBiS ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery, extraction helpers, and the consent gate live in `super`.

use super::*;
use mako_engine::envelope::Richtung;
use mako_engine::event_store::EventStore as _;
use mako_mabis::anforderung::{AnforderungState, OrderAddress};
use mako_mabis::listenabgleich::Anforderungsart;
use mako_mabis::{MabisAnforderungWorkflow, MabisListenabgleichWorkflow, MabisZpLifecycleWorkflow};

impl EdifactIngestDispatcher {
    /// Phase-2 dispatch arms for the MaBiS workflow family:
    /// `mabis-clearingliste`
    /// `mabis-billing`
    pub(super) async fn dispatch_mabis(
        &self,
        msg: &AnyMessage,
        workflow_name: &str,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        let fv = detect_format_version(msg);

        let list_order = if matches!(pid, 55065 | 55067 | 55069 | 55070 | 55195 | 55201) {
            let mode = match (
                adapters::message_parties(msg),
                super::super::market_reference::header_order_reference(msg, "AAV"),
                inbound.rolle,
            ) {
                (Some((issuer, requester)), Some(document), Some(role))
                    if !has_reference(msg, "AGI") =>
                {
                    let address = OrderAddress {
                        requester: requester.into(),
                        respondent: issuer.into(),
                        document: document.into(),
                    };
                    match_list_order(
                        &self.store,
                        self.tenant_id,
                        &address,
                        Richtung::Ausgang,
                        pid,
                        role,
                        msg,
                    )
                    .await?
                }
                _ => None,
            };
            let Some(mode) = mode else {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: "mabis-anforderung",
                    reason: "unmatched_mabis_order",
                });
            };
            Some(mode)
        } else {
            if matches!(pid, 55073 | 55223 | 13010..=13012)
                && (has_reference(msg, "AAV") || has_reference(msg, "AGI"))
            {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: "mabis-anforderung",
                    reason: "unmatched_mabis_order",
                });
            }
            None
        };
        let raw: &dyn Any = msg;
        match workflow_name {
            // ── MaBiS record-only Clearinglisten — 55067/55069/55070/55073 ────
            //
            // 55065 is **not** here: it owes a 55066 Korrekturliste and is
            // handled by `mabis-listenabgleich`.
            "mabis-clearingliste" => match pid {
                p if mako_mabis::clearingliste::CLEARINGLISTE_PIDS.contains(&p) => {
                    let cmd = adapters::mabis_clearingliste_registry().dispatch(raw, &fv)?;
                    let name = "mabis-clearingliste";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.spawn_or_resume_keyed::<MabisClearinglisteWorkflow>(
                        inbound,
                        &receipt.address,
                        name,
                        cmd,
                        &fv,
                        &[],
                        &[&receipt.contents],
                        Some(occupied_by_own_reference),
                    )
                    .await
                }
                _ => Ok(IngestOutcome::Skipped {
                    workflow_name: "mabis-clearingliste",
                    reason: "pid_not_in_dispatch_table",
                }),
            },
            // ── MaBiS-ZP lifecycle — Aktivierung/Deaktivierung ────────────────
            //
            // Both directions arrive. This participant activates its own
            // MaBiS-Zählpunkte at the BIKO and answers the Anfragen of the
            // benachbarter NB on the Netzzeitreihe axis, so an Anfrage spawns
            // and an Antwort resumes.
            //
            // The order of the three questions is load-bearing: for the eleven
            // generic Summenzeitreihen Prozessschritt 4 re-uses the *request*
            // code, so 55062/55063 are both an Anfrage PID and a Weiterleitung
            // PID and must be asked about as Anfragen first. Whether such a
            // code is an Anfrage or the forward of one is then the receiving
            // role's question: the party a series is forwarded to records it
            // (`als_weiterleitung`) and owes no Antwort.
            //
            // 55062/55063 are shared by eleven Summenzeitreihen, so membership
            // is checked against the PID set rather than resolved to a family —
            // which series a message belongs to only the adapter can say, from
            // the MaBiS-Zählpunkt it names.
            "mabis-zp-lifecycle" => {
                // 55071 / 55072 carry a Zuordnungsermächtigung, not a
                // MaBiS-Zählpunkt: their own adapter reads the (ZRT, BG, BK, LF)
                // key and day, and the workflow hands it to marktd.
                if crate::orchestrator::zuordnungsermaechtigung::ist_zuordnungsermaechtigung(pid) {
                    let cmd = crate::orchestrator::zuordnungsermaechtigung::registry()
                        .dispatch(msg as &dyn Any, &fv)?;
                    let key =
                        crate::orchestrator::zuordnungsermaechtigung::geschaeftsschluessel(msg);
                    self.spawn_or_resume_guarded::<MabisZpLifecycleWorkflow>(
                        inbound,
                        &key,
                        "mabis-zp-lifecycle",
                        cmd,
                        &fv,
                        &[],
                        mako_engine::workflow::OccupiesBusinessKey::occupies_business_key,
                    )
                    .await
                } else if !mako_mabis::serien_fuer_pid(pid).is_empty()
                    || inbound
                        .rolle
                        .is_some_and(|rolle| !mako_mabis::weiterleitungen_an(pid, rolle).is_empty())
                {
                    // A Deaktivierung 55063 carries no `SG8 SEQ+Z22` / `SG10`
                    // (UTILMD AHB Strom 2.2 Kap. 13.1, S. 835–836): the series is
                    // the one the MaBiS-ZP was activated for.
                    let malo_id = extract_malo_from_msg(msg);
                    let aktiviert = self.aktivierte_serie(malo_id.as_str()).await?;
                    let cmd = adapters::mabis_zp_lifecycle_registry(aktiviert)
                        .dispatch(msg as &dyn Any, &fv)?;
                    // Prozessschritt 4 re-uses the request code for the
                    // generic series, so a 55062/55063 reaching the party the
                    // series is forwarded to is the forward of a Vorgang the
                    // BIKO (or verantwortlicher NB) already accepted: recorded,
                    // never answered with a 55064 of its own.
                    let cmd = als_weiterleitung(cmd, inbound.rolle);
                    let (mako_mabis::ZpLifecycleCommand::ReceiveAnfrage {
                        original,
                        sender,
                        receiver,
                        ..
                    }
                    | mako_mabis::ZpLifecycleCommand::ReceiveWeiterleitung {
                        original,
                        sender,
                        receiver,
                        ..
                    }) = &cmd
                    else {
                        unreachable!("the ZP request adapter constructs ReceiveAnfrage")
                    };
                    let key = mako_engine::registry::reference_tag(&serde_json::json!((
                        "mabis-zp-request",
                        pid,
                        sender.as_str(),
                        receiver.as_str(),
                        &original.document,
                        &original.transaction,
                    )));
                    self.spawn_or_resume_keyed::<MabisZpLifecycleWorkflow>(
                        inbound,
                        &key,
                        "mabis-zp-lifecycle",
                        cmd,
                        &fv,
                        &[],
                        &[malo_id.as_str()],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else if mako_mabis::ist_antwort_pid(pid) {
                    const NAME: &str = mako_mabis::zp_lifecycle::WORKFLOW_NAME;
                    let cmd = adapters::mabis_zp_lifecycle_antwort_registry().dispatch(raw, &fv)?;
                    let (Some((responder, requester)), Some((points, reference))) =
                        (adapters::message_parties(msg), zp_reply_reference(msg, pid))
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: NAME,
                            reason: "no_correlation_key",
                        });
                    };
                    let mut matches = Vec::new();
                    for point in &points {
                        for identity in self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, point)
                            .await?
                        {
                            if identity.workflow_id.name.as_ref() != NAME
                                || matches.iter().any(|id: &ProcessIdentity| {
                                    id.process_id == identity.process_id
                                })
                            {
                                continue;
                            }
                            let process = Process::<MabisZpLifecycleWorkflow, _>::from_identity(
                                Arc::clone(&self.store),
                                identity.clone(),
                            );
                            let state = process.state().await?;
                            let Some(request) = state.sent_request() else {
                                continue;
                            };
                            let Some(original) = &request.original else {
                                continue;
                            };
                            if request.sender.as_str() == requester
                                && request.receiver.as_str() == responder
                                && points.contains(&request.mabis_zp_id.as_str())
                                && original
                                    .related_point
                                    .as_deref()
                                    .is_none_or(|p| points.contains(&p))
                                && original.transaction == reference
                                && mako_mabis::zp_lifecycle::familie_for(
                                    request.serie,
                                    request.vorgang,
                                )
                                .and_then(|f| f.antwort)
                                    == Some(pid)
                            {
                                matches.push(identity);
                            }
                        }
                    }
                    let identity = match response_identity(matches, NAME) {
                        Ok(identity) => identity,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.resume_identity::<MabisZpLifecycleWorkflow>(inbound, NAME, identity, cmd)
                        .await
                } else if mako_mabis::ist_weiterleitung_pid(pid) {
                    // A Prozessschritt-4 code addressed to a role this
                    // deployment does not act as: „Der BIKO leitet nur den
                    // nicht abgelehnten MaBiS-ZP an den BKV … weiter." The
                    // recipient's own case is taken above. It stays a
                    // coverage-gap skip so it dead-letters — the router resolved the PID, which means
                    // the transport was told this message is handled, and an
                    // acknowledged inbound message that is not processed is a
                    // § 147 AO / GoBD record.
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-zp-lifecycle",
                        reason: "pid_not_in_zp_lifecycle_for_this_role",
                    })
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-zp-lifecycle",
                        reason: "pid_not_in_zp_lifecycle_anfragen",
                    })
                }
            }
            // ── MaBiS Listenabgleich — list + Korrekturliste ──────────────────
            // A list spawns the receiver's process. A Korrekturliste resumes
            // the process of the list this participant distributed, found by
            // the Listennummer the answer echoes in `SG6 RFF+TN`; it never
            // spawns, because an answer to no list has nothing to close.
            "mabis-listenabgleich" => {
                if let Some(family) = mako_mabis::listenabgleich::familie_for_antwort(pid) {
                    let (Some(referenz), Some((respondent, issuer))) = (
                        adapters::mabis_korrekturliste_referenz(msg),
                        adapters::message_parties(msg),
                    ) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "mabis-listenabgleich",
                            reason: "no_correlation_key",
                        });
                    };
                    let cmd =
                        adapters::mabis_listenabgleich_korrektur_registry().dispatch(raw, &fv)?;
                    self.resume_by_key::<MabisListenabgleichWorkflow>(
                        inbound,
                        &mako_mabis::listenabgleich::liste_key(
                            family.liste,
                            issuer,
                            respondent,
                            &referenz,
                        ),
                        "mabis-listenabgleich",
                        cmd,
                    )
                    .await
                } else if mako_mabis::listenabgleich::familie_for(pid).is_some() {
                    let mut cmd = adapters::mabis_listenabgleich_registry().dispatch(raw, &fv)?;
                    if let mako_mabis::ListenabgleichCommand::ReceiveListe {
                        original_order, ..
                    } = &mut cmd
                    {
                        *original_order = list_order;
                    }
                    let mako_mabis::ListenabgleichCommand::ReceiveListe {
                        sender,
                        receiver,
                        listennummer,
                        ..
                    } = &cmd
                    else {
                        return Err(EngineError::Deserialization(
                            "expected a MaBiS list opening".into(),
                        ));
                    };
                    if listennummer.is_empty()
                        || sender.as_str().is_empty()
                        || receiver.as_str().is_empty()
                    {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "mabis-listenabgleich",
                            reason: "no_correlation_key",
                        });
                    }
                    let key = mako_mabis::listenabgleich::received_list_key(
                        pid,
                        sender.as_str(),
                        receiver.as_str(),
                        listennummer,
                    );
                    let name = "mabis-listenabgleich";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.spawn_or_resume_keyed::<MabisListenabgleichWorkflow>(
                        inbound,
                        &key,
                        name,
                        cmd,
                        &fv,
                        &[],
                        &[&receipt.address, &receipt.contents],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-listenabgleich",
                        reason: "pid_not_in_listenabgleich_listen",
                    })
                }
            }
            // ── MaBiS Anforderungen — ORDERS 17201–17208 ──────────────────────
            "mabis-anforderung" => {
                if pid == mako_mabis::ABLEHNUNG_PID {
                    // ORDRSP 19204 refuses an Ab-/Bestellung this side sent
                    // (17207 only). It resumes the request's process rather
                    // than spawning: answering an answer would open a stream
                    // with nothing to answer.
                    let cmd =
                        adapters::mabis_anforderung_ablehnung_registry().dispatch(raw, &fv)?;
                    let mako_mabis::AnforderungCommand::ReceiveAblehnung { original, .. } = &cmd
                    else {
                        unreachable!("the ORDRSP adapter constructs ReceiveAblehnung");
                    };
                    self.resume_by_key::<MabisAnforderungWorkflow>(
                        inbound,
                        &original.key(),
                        "mabis-anforderung",
                        cmd,
                    )
                    .await
                } else if mako_mabis::ANFORDERUNG_PIDS.contains(&pid) {
                    let cmd = adapters::mabis_anforderung_registry().dispatch(raw, &fv)?;
                    let mako_mabis::AnforderungCommand::ReceiveAnforderung {
                        sender,
                        receiver,
                        document,
                        vorgang,
                        angaben,
                        validation_passed,
                        ..
                    } = &cmd
                    else {
                        unreachable!("the order adapter returns ReceiveAnforderung")
                    };
                    let address = OrderAddress {
                        requester: sender.clone(),
                        respondent: receiver.clone(),
                        document: document.clone(),
                    };
                    let key = address.key_for(Richtung::Eingang);
                    let subscription_key = if *validation_passed
                        && *vorgang != mako_mabis::AbonnementVorgang::OhneAbo
                    {
                        mako_mabis::AnforderungKind::from_pid(pid).and_then(|kind| {
                            address.subscription_key(Richtung::Eingang, kind, angaben)
                        })
                    } else {
                        None
                    };
                    let extra: Vec<_> = subscription_key.as_deref().into_iter().collect();
                    self.spawn_or_resume_keyed::<MabisAnforderungWorkflow>(
                        inbound,
                        &key,
                        "mabis-anforderung",
                        cmd,
                        &fv,
                        &[],
                        &extra,
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-anforderung",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── MaBiS Bilanzkreisabrechnung — inbound IFTSTA ───────────────────
            //
            // A BIKO status and a peer assessment each identify one addressed series version.
            "mabis-billing" => {
                if mako_mabis::ist_zeitreihen_pid(pid) {
                    // MSCONS 13003 / 13020 / 13023 — a version of a
                    // Summenzeitreihe. The Erstaufschlag/Clearing phase it
                    // arrives in decides the Datenstatus the BIKO will assign
                    // (Kap. 3.8.3), so it is derived from the calendar here
                    // rather than taken from the message.
                    // The 13003 column names no series (MSCONS AHB 3.2 Kap.
                    // 8.3.3); the MaBiS-ZP's activation does.
                    let malo_id = extract_malo_from_msg(msg);
                    let aktiviert = self
                        .aktivierte_serie(malo_id.as_str())
                        .await?
                        .and_then(mako_mabis::ZpSerie::zeitreihe);
                    let cmd =
                        adapters::mabis_summenzeitreihe_registry(inbound.received_at, aktiviert)
                            .dispatch(msg as &dyn Any, &fv)?;
                    let (
                        Some((sender, recipient)),
                        mako_mabis::BillingCommand::ReceiveSummenzeitreihe {
                            mabis_zp,
                            bilanzierungsmonat,
                            version,
                            ..
                        },
                    ) = (adapters::message_parties(msg), &cmd)
                    else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "mabis-billing",
                            reason: "no_correlation_key",
                        });
                    };
                    let key = serde_json::to_string(&(
                        "mabis-received-series",
                        sender,
                        recipient,
                        mabis_zp.as_str(),
                        bilanzierungsmonat.as_str(),
                    ))
                    .expect("strings serialize");
                    let reply = mako_mabis::bilanzkreisabrechnung::series_reply_key(
                        mako_engine::envelope::Richtung::Eingang,
                        sender,
                        recipient,
                        mabis_zp.as_str(),
                        bilanzierungsmonat.as_str(),
                        version.as_str(),
                    );
                    return self
                        .spawn_or_resume_keyed::<MabisBillingWorkflow>(
                            inbound,
                            &key,
                            "mabis-billing",
                            cmd,
                            &fv,
                            &[],
                            &[malo_id.as_str(), &reply],
                            Some(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key),
                        )
                        .await;
                }
                if mako_mabis::IFTSTA_DATENSTATUS_PIDS.contains(&pid)
                    || pid == mako_mabis::IFTSTA_ABWEISUNG_PID
                {
                    const NAME: &str = "mabis-billing";
                    use mako_engine::envelope::Richtung;
                    let (Some((biko, participant)), Some(status), Some(role)) = (
                        adapters::message_parties(msg),
                        adapters::series_status(msg, pid),
                        inbound.rolle,
                    ) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: NAME,
                            reason: "no_correlation_key",
                        });
                    };
                    let mut matches = Vec::new();
                    for direction in [Richtung::Ausgang, Richtung::Eingang] {
                        let key = mako_mabis::bilanzkreisabrechnung::series_reply_key(
                            direction,
                            biko,
                            participant,
                            status.point,
                            status.month,
                            status.version.as_str(),
                        );
                        for id in self
                            .store
                            .as_process_registry()
                            .lookup_correlated(self.tenant_id, &key)
                            .await?
                            .into_iter()
                            .filter(|id| id.workflow_id.name.as_ref() == NAME)
                        {
                            let process = Process::<MabisBillingWorkflow, _>::from_identity(
                                self.store.clone(),
                                id.clone(),
                            );
                            let state = process.state().await?;
                            let Some(data) = state.data() else {
                                continue;
                            };
                            let Some(original) = data.version(&status.version) else {
                                continue;
                            };
                            let axis = if data.zeitreihe.familie() == mako_mabis::Familie::Aauez {
                                self.aktivierte_serie(status.point).await?
                            } else {
                                None
                            };
                            if original.direction == direction
                                && data.mabis_zp.as_str() == status.point
                                && data.bilanzierungsmonat.as_str() == status.month
                                && mako_mabis::bilanzkreisabrechnung::series_status_matches(
                                    data.zeitreihe,
                                    axis,
                                    direction,
                                    pid,
                                    role,
                                    status.code,
                                    &status.evidence,
                                )
                                && (original.assessment.as_ref().is_some_and(|a| {
                                    a.pid.as_u32() == 21_005 && a.at <= status.evidence.at
                                }) || !status
                                    .evidence
                                    .supplementary
                                    .iter()
                                    .any(|e| e.category == "Z13"))
                            {
                                matches.push(id);
                            }
                        }
                    }
                    let identity = match response_identity(matches, NAME) {
                        Ok(id) => id,
                        Err(outcome) => return Ok(outcome),
                    };
                    let cmd = adapters::mabis_registry().dispatch(msg as &dyn Any, &fv)?;
                    self.resume_identity::<MabisBillingWorkflow>(inbound, NAME, identity, cmd)
                        .await
                } else if mako_mabis::IFTSTA_PRUEFMITTEILUNG_PIDS.contains(&pid) {
                    let (Some((sender, recipient)), Some(status), Some(role)) = (
                        adapters::message_parties(msg),
                        adapters::series_status(msg, pid),
                        inbound.rolle,
                    ) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: "mabis-billing",
                            reason: "no_correlation_key",
                        });
                    };
                    let assessment = status.assessment(
                        mako_engine::types::Pruefidentifikator::new(pid)
                            .map_err(EngineError::Deserialization)?,
                    );
                    let key = mako_mabis::bilanzkreisabrechnung::series_reply_key(
                        mako_engine::envelope::Richtung::Ausgang,
                        sender,
                        recipient,
                        status.point,
                        status.month,
                        status.version.as_str(),
                    );
                    let cmd = mako_mabis::BillingCommand::AssessVersion {
                        role: role.into(),
                        axis: self.aktivierte_serie(status.point).await?,
                        assessment: Box::new(assessment),
                        wire: None,
                        message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                    };
                    self.resume_by_key::<MabisBillingWorkflow>(inbound, &key, "mabis-billing", cmd)
                        .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-billing",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            // ── MaBiS normierte Profile — MSCONS 13010–13012, ORDERS 17211 ────
            "mabis-profile" => {
                if pid == mako_mabis::REKLAMATION_PID {
                    let cmd = adapters::mabis_profil_reklamation_registry().dispatch(raw, &fv)?;
                    let mako_mabis::ProfilCommand::ReceiveReklamation { reklamation, .. } = &cmd
                    else {
                        unreachable!("the profile complaint adapter returns ReceiveReklamation")
                    };
                    let key = mako_mabis::issued_profile_key(
                        reklamation.nb.as_str(),
                        reklamation.lf.as_str(),
                        &reklamation.reklamierte_nachricht,
                    );
                    self.resume_by_key::<mako_mabis::MabisProfilWorkflow>(
                        inbound,
                        &key,
                        "mabis-profile",
                        cmd,
                    )
                    .await
                } else if mako_mabis::profil_pids().contains(&pid) {
                    let cmd = adapters::mabis_profil_registry().dispatch(raw, &fv)?;
                    let name = "mabis-profile";
                    let receipt = match self.market_document_receipt(msg, name).await? {
                        Ok(receipt) => receipt,
                        Err(outcome) => return Ok(outcome),
                    };
                    self.spawn_or_resume_keyed::<mako_mabis::MabisProfilWorkflow>(
                        inbound,
                        &receipt.address,
                        name,
                        cmd,
                        &fv,
                        &[],
                        &[&receipt.contents],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    Ok(IngestOutcome::Skipped {
                        workflow_name: "mabis-profile",
                        reason: "pid_not_in_dispatch_table",
                    })
                }
            }
            wf_name => unknown_workflow_skip(wf_name, pid),
        }
    }
}

impl EdifactIngestDispatcher {
    /// The series the MaBiS-ZP `zp` is activated for, read off the
    /// `mabis-zp-lifecycle` processes filed under it.
    ///
    /// A version is sent only for an activated MaBiS-ZP (BK6-24-174 Anlage 3
    /// Kap. 7.4.1, S. 83), and the activation — 55062 with its `CAV` — is the
    /// one message that names the series: neither the MSCONS version nor the
    /// Deaktivierung 55063 does. `None` when no activation is on record. Two
    /// activations naming different series are refused: one MaBiS-ZP is one
    /// series.
    async fn aktivierte_serie(&self, zp: &str) -> Result<Option<mako_mabis::ZpSerie>, EngineError> {
        activation_series(&self.store, self.tenant_id, zp).await
    }
}

fn has_reference(msg: &AnyMessage, qualifier: &str) -> bool {
    msg.segments()
        .iter()
        .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier))
}

/// UTILMD Strom AHB 2.2 ch. 13.2–13.4, 13.7 and 13.11: SG1 AAV is the original ORDERS BGM `[503]`.
pub(crate) async fn match_list_order(
    store: &Arc<SlateDbStore>,
    tenant: TenantId,
    address: &OrderAddress,
    direction: Richtung,
    pid: u32,
    local_role: &str,
    msg: &AnyMessage,
) -> Result<Option<mako_mabis::listenabgleich::ListOrder>, EngineError> {
    let mut ids = store
        .as_process_registry()
        .lookup_correlated(tenant, &address.key_for(direction))
        .await?;
    ids.retain(|id| id.workflow_id.name.as_ref() == mako_mabis::anforderung::WORKFLOW_NAME);
    let [id] = ids.as_slice() else {
        return Ok(None);
    };
    let process = Process::<MabisAnforderungWorkflow, _>::from_identity(store.clone(), id.clone());
    let state = process.state().await?;
    let (kind, mode, scope) = match &state {
        AnforderungState::Gesendet {
            original,
            kind,
            vorgang,
            angaben,
        } if direction == Richtung::Ausgang
            && original == address
            && kind.requester_role() == local_role =>
        {
            (*kind, *vorgang, angaben)
        }
        AnforderungState::Erhalten(data)
            if direction == Richtung::Eingang
                && data.sender == address.requester
                && data.receiver == address.respondent
                && data.document == address.document
                && data.kind.target_roles().contains(&local_role) =>
        {
            (data.kind, data.vorgang, &data.angaben)
        }
        _ => return Ok(None),
    };
    if kind.list_pid() != Some(pid) || mode == mako_mabis::AbonnementVorgang::Abbestellung {
        return Ok(None);
    }
    let AnyMessage::Utilmd(list) = msg else {
        return Ok(None);
    };
    let mut months = list.dtm().iter().filter(|d| d.qualifier == "157");
    let Some(month) = months
        .next()
        .filter(|d| months.next().is_none() && d.format.as_deref() == Some("610"))
        .and_then(|d| d.value_str())
        .filter(|v| edifact::DtmValue::parse(v, "610").is_ok())
    else {
        return Ok(None);
    };
    let role = if direction == Richtung::Eingang {
        local_role
    } else {
        match (scope.list_issuer_role.as_deref(), kind.target_roles()) {
            (Some(role), known) if known.contains(&role) => role,
            (None, [only]) => *only,
            _ => return Ok(None),
        }
    };
    if !list_objects_match(list, pid, scope, role, mode.imd(kind) == "Z01") {
        return Ok(None);
    }
    let mode = if mode.imd(kind) == "Z01" {
        let Some(start) = scope.ausfuehrungsdatum.as_deref() else {
            return Ok(None);
        };
        let Some(key) = address.subscription_key(direction, kind, scope) else {
            return Ok(None);
        };
        if start
            .get(..7)
            .is_none_or(|day| day.replace('-', "").as_str() > month)
        {
            return Ok(None);
        }
        let mut dates = list.dtm().iter().filter(|d| d.is_document_date());
        let Some(sent) = dates
            .next()
            .filter(|_| dates.next().is_none())
            .and_then(|d| {
                edifact::DtmValue::parse(d.value_str()?, d.format.as_deref()?)
                    .ok()?
                    .to_offset_date_time()
                    .ok()
            })
        else {
            return Ok(None);
        };
        let events = store.load(process.stream_id()).await?;
        let Some(event) = events.first() else {
            return Ok(None);
        };
        let observed = event.received_at.unwrap_or(event.timestamp);
        let subscription = store
            .as_process_registry()
            .lookup_correlated(tenant, &key)
            .await?;
        for entry in subscription.into_iter().filter(|id| {
            id.process_id != process.process_id()
                && id.workflow_id.name.as_ref() == mako_mabis::anforderung::WORKFLOW_NAME
        }) {
            let competing =
                Process::<MabisAnforderungWorkflow, _>::from_identity(store.clone(), entry);
            let events = store.load(competing.stream_id()).await?;
            let Some(event) = events.first() else {
                continue;
            };
            let later = event.received_at.unwrap_or(event.timestamp);
            if later < observed {
                continue;
            }
            // A renewed subscription supplies the reference from receipt onward (MaBiS ch. 7.5.1, p. 86).
            let competing = competing.state().await?;
            let (operation, effective) = match &competing {
                AnforderungState::Gesendet {
                    vorgang, angaben, ..
                } => (*vorgang, angaben.ausfuehrungsdatum.as_deref()),
                AnforderungState::Erhalten(data) => {
                    (data.vorgang, data.angaben.ausfuehrungsdatum.as_deref())
                }
                _ => continue,
            };
            if operation == mako_mabis::AbonnementVorgang::Bestellung && later <= sent {
                return Ok(None);
            }
            let Some(last) =
                effective.filter(|_| operation == mako_mabis::AbonnementVorgang::Abbestellung)
            else {
                continue;
            };
            // The final reporting month is included; the BG-CL names its last transmission date instead.
            // MaBiS ch. 7.6.2, 8.6.2, 9.5.2, 10.7.2, 11.5.2 and 17.3.2.7.2, pp. 88, 99, 111, 132, 151, 248.
            let expired = if pid == 55195 {
                mako_fristen::berlin_date(sent).to_string().as_str() > last
            } else {
                last.get(..7)
                    .is_some_and(|day| day.replace('-', "").as_str() < month)
            };
            if expired {
                return Ok(None);
            }
        }
        Anforderungsart::Abonnement
    } else {
        if scope.zeitintervall.as_deref() != Some(month) {
            return Ok(None);
        }
        Anforderungsart::Einzelanforderung
    };
    Ok(Some(mako_mabis::listenabgleich::ListOrder {
        mode,
        issuer_role: role.into(),
    }))
}

fn list_objects_match(
    list: &edi_energy::messages::utilmd::UtilmdMessage,
    pid: u32,
    scope: &mako_mabis::anforderung::AnforderungAngaben,
    issuer: &str,
    subscription: bool,
) -> bool {
    let mut heads = list
        .transactions()
        .iter()
        .filter(|t| t.ide.qualifier == "Z01");
    let Some(head) = heads.next().filter(|_| heads.next().is_none()) else {
        return false;
    };
    if pid == 55067 {
        // A 55067 either lists the assigned series or gives the applicable negative decision (UTILMD Strom AHB 2.2 pp. 852–853).
        let members = list.transactions().iter().any(|t| t.ide.qualifier == "24");
        let expected = match (issuer, subscription) {
            ("NB", false) => "E_0068",
            ("NB", true) => "E_0104",
            ("ÜNB", false) => "E_0039",
            ("ÜNB", true) => "E_0105",
            _ => return false,
        };
        let statuses = head
            .sts
            .iter()
            .filter(|s| s.category.as_deref() == Some("E01"))
            .count();
        if statuses != usize::from(!members)
            || !members
                && !head
                    .antwort()
                    .is_some_and(|s| s.codeliste.as_deref() == Some(expected) && s.code == "A01")
        {
            return false;
        }
        let characteristics =
            |tx: &edi_energy::UtilmdTransaction, category: &str, expected: Option<&str>| {
                let mut values = tx
                    .sequences
                    .iter()
                    .filter(|s| s.seq.action.as_deref() == Some("Z22"))
                    .flat_map(|s| &s.characteristics)
                    .map(|c| &c.cci)
                    .filter(|c| c.category.as_deref() == Some(category));
                values.next().is_some_and(|c| {
                    expected.is_some() && c.characteristic_id.as_deref() == expected
                }) && values.next().is_none()
            };
        return characteristics(head, "Z19", scope.bilanzkreis.as_deref())
            && list
                .transactions()
                .iter()
                .filter(|t| t.ide.qualifier == "24")
                .all(|member| {
                    characteristics(member, "Z19", scope.bilanzkreis.as_deref())
                        && scope
                            .bilanzierungsgebiet
                            .as_deref()
                            .is_none_or(|area| characteristics(member, "Z20", Some(area)))
                });
    }
    let mut points = head.locations.iter().filter(|l| l.qualifier == "Z15");
    if !points
        .next()
        .is_some_and(|p| scope.meldepunkt.is_some() && p.location_id == scope.meldepunkt)
        || points.next().is_some()
    {
        return false;
    }
    scope.version.as_deref().is_none_or(|expected| {
        let mut versions = head
            .sequences
            .iter()
            .filter(|s| s.seq.action.as_deref() == Some("Z22"))
            .flat_map(|s| &s.references)
            .filter(|r| r.qualifier == "AUU");
        versions
            .next()
            .is_some_and(|r| r.reference.as_deref() == Some(expected))
            && versions.next().is_none()
    })
}

/// Turn the adapter's `ReceiveAnfrage` into a `ReceiveWeiterleitung` when the
/// code is the family's Prozessschritt-4 code and this deployment acts as the
/// role the series is forwarded to ([`mako_mabis::ZpSerie::weiterleitung_an`]).
fn als_weiterleitung(
    cmd: mako_mabis::ZpLifecycleCommand,
    rolle: Option<&str>,
) -> mako_mabis::ZpLifecycleCommand {
    let mako_mabis::ZpLifecycleCommand::ReceiveAnfrage {
        original,
        pid,
        serie,
        vorgang,
        mabis_zp_id,
        sender,
        receiver,
        billing_period,
        document_date,
        message_ref,
        validation_passed,
        validation_errors,
    } = cmd
    else {
        return cmd;
    };
    let weitergeleitet = rolle.is_some()
        && serie.weiterleitung_an() == rolle
        && mako_mabis::familie_for(serie, vorgang).and_then(|f| f.weiterleitung)
            == Some(pid.as_u32());
    if weitergeleitet {
        mako_mabis::ZpLifecycleCommand::ReceiveWeiterleitung {
            original,
            pid,
            serie,
            vorgang,
            mabis_zp_id,
            sender,
            receiver,
            billing_period,
            document_date,
            message_ref,
            validation_passed,
            validation_errors,
        }
    } else {
        mako_mabis::ZpLifecycleCommand::ReceiveAnfrage {
            original,
            pid,
            serie,
            vorgang,
            mabis_zp_id,
            sender,
            receiver,
            billing_period,
            document_date,
            message_ref,
            validation_passed,
            validation_errors,
        }
    }
}

pub(crate) async fn activation_series(
    store: &Arc<SlateDbStore>,
    tenant_id: TenantId,
    zp: &str,
) -> Result<Option<mako_mabis::ZpSerie>, EngineError> {
    if zp.is_empty() {
        return Ok(None);
    }
    let identities = store
        .as_process_registry()
        .lookup_correlated(tenant_id, zp)
        .await?;
    let mut gefunden: Option<mako_mabis::ZpSerie> = None;
    for identity in identities
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == "mabis-zp-lifecycle")
    {
        let process = Process::<MabisZpLifecycleWorkflow, Arc<SlateDbStore>>::from_identity(
            Arc::clone(store),
            identity,
        );
        let state = process.state().await?;
        let Some(data) = state.data() else { continue };
        if data.vorgang != mako_mabis::ZpVorgang::Aktivierung {
            continue;
        }
        match gefunden {
            Some(bekannt) if bekannt != data.serie => {
                return Err(EngineError::Deserialization(format!(
                    "MaBiS-ZP '{zp}' is activated for both {} and {}",
                    bekannt.label(),
                    data.serie.label()
                )));
            }
            _ => gefunden = Some(data.serie),
        }
    }
    Ok(gefunden)
}

/// Z15 and SG6 TN belong to the same IDE (UTILMD AHB Strom 2.2 ch. 13.1 pp. 834–835 and 13.16 pp. 933–934).
fn zp_reply_reference(msg: &AnyMessage, pid: u32) -> Option<(Vec<&str>, &str)> {
    let AnyMessage::Utilmd(message) = msg else {
        return None;
    };
    let [tx] = message.transactions() else {
        return None;
    };
    if tx.ide.qualifier != "24" {
        return None;
    }
    let points: Vec<_> = tx
        .locations
        .iter()
        .filter(|l| l.qualifier == "Z15")
        .map(|l| l.location_id.as_deref().filter(|p| !p.is_empty()))
        .collect::<Option<_>>()?;
    let paired = pid == 55_237;
    match points.as_slice() {
        [_] if !paired => (),
        [first, second] if paired && first != second => (),
        _ => return None,
    }
    let mut refs = tx
        .references
        .iter()
        .filter(|r| r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER);
    let reference = refs.next()?.reference.as_deref()?;
    (!reference.trim().is_empty() && refs.next().is_none()).then_some((points, reference))
}
