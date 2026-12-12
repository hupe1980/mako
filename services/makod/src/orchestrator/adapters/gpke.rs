//! GPKE (Strom) adapter registries.
//!
//! Split out of the flat `adapters` module; shared helpers live in `super`.

use super::*;
// ── GPKE UTILMD Anfrage (PIDs 55001, 55002, 55016) ──────────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeSupplierChangeWorkflow`].
///
/// Registers one adapter covering all current BDEW format versions.
/// Extracts UTILMD S2.x fields to construct a
/// [`SupplierChangeCommand::ReceiveUtilmd`] for the 3 inbound ANFRAGE PIDs:
/// 55001–55002 (Lieferbeginn/Lieferende) and 55016 (Kündigung).
/// Outbound ANTWORT PIDs (55002/55003, 55005/55006, 55017, 55018) are handled separately.
/// ORDERS Sperrung (PIDs 17115/17116/17117) uses [`gpke_sperrung_registry`].
#[must_use]
pub fn gpke_registry() -> AdapterRegistry<GpkeSupplierChangeWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GPKE adapter".into())
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE supplier-change adapter: expected UTILMD".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!("GPKE adapter: PID detection failed: {e}"))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            Ok(SupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                // `SG4 DTM+92` „Beginn zum" — the Lieferbeginn of an
                // Anmeldung — or `DTM+93` „Ende zum", the Lieferende of an
                // Abmeldung (55004 / 44004), which carries no `92`. `163` is
                // an MSCONS qualifier. Reading the wrong one yields an empty
                // `process_date`, which `processd` cannot decide on and the
                // answer cannot restate.
                process_date: {
                    let first = u.transactions().first();
                    super::prozesstag(
                        super::sg4_dtm(first, edi_energy::utilmd_codes::dtm::BEGINN_ZUM).or_else(
                            || super::sg4_dtm(first, edi_energy::utilmd_codes::dtm::ENDE_ZUM),
                        ),
                        super::utilmd_sparte(u),
                    )?
                    .unwrap_or_default()
                },
                fixed_term: if pid.as_u32() == 55_001 {
                    super::strom_fixed_term(u, validation_passed)?
                } else {
                    None
                },
                // `SG4 IDE+24` DE 7402 — echoed in `SG6 RFF+TN` on the NB's
                // 55036 Information über existierende Zuordnung, where the AHB
                // marks it Muss.
                vorgangsnummer: u
                    .transactions()
                    .first()
                    .and_then(|t| t.vorgangsnummer())
                    .map(ToOwned::to_owned),
                // `SG8 SEQ+Z79` DE 1050 — the Produktpaket-ID the Anmeldung
                // offers. The Bestätigung echoes it in `SG6 RFF+Z60`
                // („Informativ zur Umsetzung geplantes Produktpaket"), where
                // the AHB marks it Muss: the NB says which of the offered
                // packages it will actually implement, and unless it says
                // otherwise that is the one it was asked for.
                produktpaket_id: angebotenes_produktpaket(u),
                // `SG12 NAD+Z09` — copied verbatim onto the NB's 55010, where
                // Bedingung [279] marks it Muss on a verbrauchende oder ruhende
                // Marktlokation and [572] names it „Kundenname aus Anmeldung
                // Lieferant neu".
                kunde_name: u
                    .transactions()
                    .first()
                    .and_then(|t| t.kunde())
                    .and_then(edi_energy::messages::utilmd::UtilmdParty::name),
                kunde_namensformat: u
                    .transactions()
                    .first()
                    .and_then(|t| t.kunde())
                    .and_then(|k| k.nad.name_format.clone()),
                // `SG10 CCI+Z20` — „Bilanzierungsgebiet, in dem die
                // Marktlokation liegt" (MIG Strom Nr 00123), the EIC in DE 7037
                // with no `CAV`. It is what `processd`'s NB check 4 reads; a
                // message that omits it falls back to marktd's own record for
                // the Marktlokation.
                bilanzierungsgebiet: extract_bilanzierungsgebiet(u.segments()),
                // `SG8 SEQ+Z79` / `SG10 CAV+ZV4` — the Bilanzkreis processd
                // holds against the Zuordnungsermächtigungen (E_0622
                // Prüfschritt 60).
                bilanzkreis: u
                    .transactions()
                    .first()
                    .and_then(|t| t.bilanzkreis())
                    .map(ToOwned::to_owned),
                // Bilanzierungsmethode from UTILMD TM+EM segment.
                // TM qualifier Z01 = SLP, Z02 = RLM, Z04 = IMS.
                // Extracted from the message-level raw segments: TM segment
                // immediately after the first IDE in the SG4 transaction group.
                bilanzierungsmethode: extract_bilanzierungsmethode(u.segments()),
                // Gas GaBi RLM Fallgruppe from UTILMD TM+Z10 segment.
                // Only populated for Gas PIDs; Strom UTILMD has no TM+Z10.
                fallgruppe: extract_fallgruppe(u.segments()),
                // SG4 STS Transaktionsgrund (Statuskategorie 7) — drives the
                // `mako-pruefung` date-plausibility rules (retroactive Einzug).
                //
                // The value is DE 9013 in C556 (`STS+7++E01'`), not DE 4405 in
                // C555: the UTILMD MIG marks C555 *nicht benutzt* for this
                // Statuskategorie, so reading it yields `None` for every
                // conformant message.
                // `STS+7++<grund>:<ergaenzung>:<befristet>` — read from the
                // positionally parsed `UtilmdTransaction::transaktionsgrund`,
                // not from the `Sts` list. `Sts::reason_code` deserializes DE
                // 9013's *first* C556 only, so a code-addressed scan for the
                // Ergänzung at element 3 could never match it.
                transaktionsgrund: u
                    .transactions()
                    .first()
                    .and_then(|t| t.transaktionsgrund())
                    .map(|g| g.grund),
                // DE 9013 element 3 — `ZW4` verbrauchende, `ZW3` erzeugende,
                // `ZAP` ruhende Marktlokation. `processd` maps it onto the
                // `mako_pruefung::Marktlokationsart` that decides which of
                // `E_0622`'s two disjoint code spaces answers.
                transaktionsgrund_ergaenzung: u
                    .transactions()
                    .first()
                    .and_then(|t| t.transaktionsgrund())
                    .and_then(|g| g.ergaenzung),
                // SG10 `CCI+Z22` DE 7037 — the Veräußerungsform of an
                // erzeugende Marktlokation.
                veraeusserungsform: extract_veraeusserungsform(u.segments()),
                // `SG8` Produkt-Code 9991000002090 — Muss on a Geschäftsvorfall
                // 3, and the share `E_0623` Prüfschritt 520 measures the freed
                // Tranchen against. Only the „prozentuale Aufteilung"
                // Produkteigenschaft yields one; the Aufteilungsfaktor and the
                // Technische-Ressourcen forms are different quantities and
                // arrive as `None` rather than as a number that is not a share.
                tranchengroesse_prozent: u
                    .transactions()
                    .first()
                    .and_then(|t| t.tranchengroesse())
                    .and_then(|t| t.prozent_wert().map(ToOwned::to_owned)),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE ORDERS Sperrung (PIDs 17115, 17116, 17117) ──────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeSperrungWorkflow`].
///
/// Extracts ORDERS 1.4b fields from an inbound Sperrauftrag / Entsperrauftrag
/// (PIDs 17115/17116/17117) to construct a [`SperrungCommand::ReceiveSperrung`].
///
/// **Message format**: ORDERS (AWH Sperrprozesse Strom, BK6-22-024).
/// The Marktlokation is carried in the LOC segment (element 1, component 0).
///
/// **PID 55555** ("Anfrage Daten der individuellen Bestellung", GPKE Teil 4)
/// is a completely separate UTILMD-based data-request process and must NOT
/// be routed to this adapter.
#[must_use]
pub fn gpke_sperrung_registry() -> AdapterRegistry<GpkeSperrungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GPKE Sperrung adapter".into())
            })?;

            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Sperrung adapter: expected ORDERS message (PIDs 17115/17116/17117)"
                        .into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Sperrung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            let location_id = mako_engine::types::MaLo::new(
                o.segments()
                    .iter()
                    .find(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"))
                    .and_then(|s| s.component_str(1, 0))
                    .unwrap_or(""),
            );

            Ok(SperrungCommand::ReceiveSperrung {
                document_number: o
                    .bgm()
                    .and_then(|b| b.document_id.clone())
                    .unwrap_or_default(),
                content_digest: super::msb_eingang::order_content_digest(o)?,
                pid,
                sender: mako_engine::types::MarktpartnerCode::new(
                    o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: mako_engine::types::MarktpartnerCode::new(
                    o.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id,
                document_date: o
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: mako_engine::types::MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE INVOIC billing (PIDs 31001, 31002, 31004–31008) ─────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeAbrechnungWorkflow`].
///
/// Extracts INVOIC 2.x fields to construct an
/// [`InvoicCommand::ReceiveInvoic`] for any of the INVOIC-based GPKE
/// billing PIDs (31001–31008: Netznutzungsabrechnung, Mehr-/Mindermengen Strom).
#[must_use]
pub fn gpke_abrechnung_registry() -> AdapterRegistry<GpkeAbrechnungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Abrechnung adapter".into(),
                )
            })?;

            let AnyMessage::Invoic(inv) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Abrechnung adapter: expected INVOIC message".into(),
                ));
            };

            let pid = edi_energy::EdiEnergyMessage::detect_pruefidentifikator(inv)
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Abrechnung adapter: no Prüfidentifikator in the INVOIC ({e})"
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

// ── GPKE billing — REMADV payment advice (PIDs 33001–33004) ──────────────────

/// Read the payer’s payment advice for an issued invoice.
#[must_use]
pub fn gpke_abrechnung_remadv_registry() -> AdapterRegistry<GpkeAbrechnungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(is_known_fv, invoice_payment_command));
    registry
}

// ── GPKE billing — COMDIS payment rejection (PID 29001) ──────────────────────

/// Read the issuer’s correctness notice for a disputed invoice.
#[must_use]
pub fn gpke_abrechnung_comdis_registry() -> AdapterRegistry<GpkeAbrechnungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(is_known_fv, invoice_correctness_command));
    registry
}

// ── GPKE UTILMD Antwort (PIDs 55002/55003, 55005/55006, 55017, 55018) — LF role ──

/// Build an [`AdapterRegistry`] for [`GpkeLfAnmeldungWorkflow`].
///
/// Handles inbound NB/LFA response PIDs (55002/55003, 55005/55006, 55017/55018,
/// 55078/55080) when `makod` acts as the **Lieferant** — i.e. we previously sent
/// the ANFRAGE outbound and are now receiving the NB/LFA acknowledgement.
///
/// The AHB lays each Anwendungsfall out as the triple
/// `(Anfrage, Bestätigung, Ablehnung)`, so `accepted` is derived from the PID:
/// - 55002 (Bestätigung Anmeldung), 55005 (Bestätigung Abmeldung),
///   55017 (Bestätigung Kündigung), 55078 (Bestätigung Anmeldung erz. MaLo)
///   → `accepted = true`
/// - 55003 (Ablehnung Anmeldung), 55006 (Ablehnung Abmeldung),
///   55018 (Ablehnung Kündigung), 55080 (Ablehnung erz. MaLo)
///   → `accepted = false`
///
/// An optional rejection reason is extracted from the first `STS` segment's
/// free-text description when present.
#[must_use]
pub fn gpke_lf_anmeldung_registry() -> AdapterRegistry<GpkeLfAnmeldungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE LF-Anmeldung adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE LF-Anmeldung adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE LF-Anmeldung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (_, accepted) = mako_gpke::lf_anmeldung::original_supplier_request(pid.as_u32())
                .ok_or_else(|| {
                    EngineError::Deserialization(format!("unexpected supplier reply PID {pid}"))
                })?;

            // Extract the rejection reason from the first transaction's FTX
            // segment (typically qualifier AAI or ZZZ in 55004/55006).
            // For acceptance PIDs this is typically absent; returns None.
            let reason = u
                .transactions()
                .first()
                .and_then(|tx| tx.ftx.first())
                .and_then(|f| f.text.clone());

            // `SG4 STS+E01`: the code is what the answer means, the
            // Codeliste which tree defines it.
            let antwort = u
                .transactions()
                .first()
                .and_then(|tx| tx.antwort())
                .map(|a| {
                    mako_engine::envelope::Antwortcode::new(a.code.clone(), a.codeliste.clone())
                });

            Ok(LfAnmeldungCommand::HandleAntwort {
                response_pid: pid,
                accepted,
                reason,
                response_ref: MessageRef::new(msg.message_ref()),
                antwort,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the NB's answer to the Lieferant's
/// Anmeldung neue Marktlokation (55602–55605) — a
/// [`LfAnmeldungCommand::HandleNeuanlageAntwort`] carrying the Marktlokation
/// the answer names in `SG5 LOC+Z16`, Muss on a Bestätigung (UTILMD AHB Strom
/// 2.2 S. 97, 112).
#[must_use]
pub fn gpke_lf_neuanlage_antwort_registry() -> AdapterRegistry<GpkeLfAnmeldungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Neuanlage-Antwort adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Neuanlage-Antwort adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Neuanlage-Antwort adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let tx = u.transactions().first();
            let marktlokation = tx
                .and_then(|t| {
                    t.locations.iter().find(|l| {
                        l.qualifier == edi_energy::Lokationstyp::Marktlokation.qualifier_code()
                    })
                })
                .and_then(|l| l.location_id.clone())
                .filter(|m| !m.is_empty())
                .map(MaLo::new);
            Ok(LfAnmeldungCommand::HandleNeuanlageAntwort {
                response_pid: pid,
                reason: tx.and_then(|t| t.ftx.first()).and_then(|f| f.text.clone()),
                response_ref: MessageRef::new(msg.message_ref()),
                antwort: tx.and_then(|t| t.antwort()).map(|a| {
                    mako_engine::envelope::Antwortcode::new(a.code.clone(), a.codeliste.clone())
                }),
                marktlokation,
            })
        },
    ));
    registry
}

// ── GPKE Neuanlage (PIDs 55600, 55601) ───────────────────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeNeuanlageWorkflow`].
///
/// Adapts inbound UTILMD PIDs 55600 (neue verbrauchende MaLo) and 55601
/// (neue erzeugende MaLo) from the Lieferant to a
/// [`NeuanlageCommand::ReceiveAnmeldung`].
///
/// AHB validation is performed inline; `validation_passed` is set accordingly.
/// Acceptance/rejection is decided by the NB ERP via a subsequent
/// `SendAntwort` command.
///
#[must_use]
pub fn gpke_neuanlage_registry() -> AdapterRegistry<GpkeNeuanlageWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Neuanlage adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Neuanlage adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Neuanlage adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            Ok(NeuanlageCommand::ReceiveAnmeldung {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                process_date: super::prozesstag(
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::BEGINN_ZUM,
                    ),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
                vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                produktpaket_id: angebotenes_produktpaket(u),
            })
        },
    ));
    registry
}

/// `SG8 SEQ+Z79` DE 1050 — the Produktpaket-ID an Anmeldung offers. Its
/// Bestätigung names it in `SG6 RFF+Z60` („Informativ zur Umsetzung geplantes
/// Produktpaket"), Muss there: the NB says which of the offered packages it
/// will implement, and unless it says otherwise that is the one it was asked
/// for.
fn angebotenes_produktpaket(u: &edi_energy::messages::utilmd::UtilmdMessage) -> Option<String> {
    u.transactions().first().and_then(|t| {
        t.sequences
            .iter()
            .find(|s| {
                s.seq.action.as_deref() == Some(edi_energy::utilmd_codes::produkt::SEQ_PRODUKTPAKET)
            })
            .and_then(|s| s.seq.sequence_id.clone())
    })
}

// ── GPKE Abrechnungsdaten (PIDs 55156/55220/55673) ───────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeAbrechnungsdatenWorkflow`].
///
/// Adapts an inbound UTILMD Rückmeldung / Bestellung Abrechnungsdaten (LF → NB,
/// GPKE Teil 2 Kap. 3.1) to a [`GpkeAbrechnungsdatenCommand::ReceiveRueckmeldung`].
/// The NB answers with an IFTSTA 21047 via a later `SendBearbeitungsstand`.
#[must_use]
pub fn gpke_abrechnungsdaten_registry() -> AdapterRegistry<GpkeAbrechnungsdatenWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Abrechnungsdaten adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Abrechnungsdaten adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Abrechnungsdaten adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (mut validation_passed, validation_errors) = super::ahb_verdict(msg);

            // A successful parse alone cannot establish that the PID has binding AHB rules.
            if validation_passed {
                let has_ahb_rules = edi_energy::Pruefidentifikator::new(pid.as_u32())
                    .map(|edi_pid| {
                        edi_energy::registry::ReleaseRegistry::global()
                            .pid_has_ahb_rules(edi_energy::MessageType::Utilmd, edi_pid)
                    })
                    .unwrap_or(false);
                if !has_ahb_rules {
                    tracing::warn!(
                        pid = pid.as_u32(),
                        message_ref = msg.message_ref(),
                        "GPKE Abrechnungsdaten adapter: no UTILMD AHB profile compiled for \
                         this PID — vacuous validation forced to failed."
                    );
                    validation_passed = false;
                }
            }

            Ok(GpkeAbrechnungsdatenCommand::ReceiveRueckmeldung {
                original_transaction: super::original_utilmd_transaction(u).map(str::to_owned),
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                // `IDE` DE 7402 — what the IFTSTA 21047 answer names in
                // `SG15 RFF+ACW`.
                vorgangsnummer: u
                    .transactions()
                    .first()
                    .and_then(|t| t.vorgangsnummer())
                    .unwrap_or("")
                    .to_owned(),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE NB-initiated Lieferende (PID 55007) ─────────────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeLfAbmeldungWorkflow`].
///
/// Adapts inbound UTILMD PID 55007 (Ankündigung Lieferende, NB → LF) to a
/// [`LfAbmeldungCommand::ReceiveAnkuendigung`].
///
/// AHB validation is performed inline; `validation_passed` is set accordingly.
/// The LF ERP responds with a subsequent `SendAntwort` command (within 24h).
#[must_use]
pub fn gpke_lf_abmeldung_registry() -> AdapterRegistry<GpkeLfAbmeldungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE LF-Abmeldung adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE LF-Abmeldung adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE LF-Abmeldung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (mut validation_passed, validation_errors) = super::ahb_verdict(msg);

            // ── PID 55007 — vacuous-validation guard ──────────────────────
            // PID 55007 (Ankündigung NB-seitiges Lieferende, NB → LFN) is
            // present in UTILMD AHB Strom 2.1 (FV2025-10-01) but has no
            // compiled AHB profile in the edi-energy profile set (import gap).
            // Without AHB rules, validate() returns is_valid()=true (zero
            // rules checked). Guard against that false positive by forcing
            // validation_passed=false until a proper profile is imported.
            if validation_passed {
                let has_ahb_rules = edi_energy::Pruefidentifikator::new(pid.as_u32())
                    .map(|edi_pid| {
                        edi_energy::registry::ReleaseRegistry::global()
                            .pid_has_ahb_rules(edi_energy::MessageType::Utilmd, edi_pid)
                    })
                    .unwrap_or(false);
                if !has_ahb_rules {
                    tracing::warn!(
                        pid = pid.as_u32(),
                        message_ref = msg.message_ref(),
                        "GPKE LF-Abmeldung adapter: PID {} (NB-seitiges Lieferende) \
                         has no UTILMD AHB profile in the compiled profile set — \
                         import gap; vacuous validation forced to failed.",
                        pid.as_u32(),
                    );
                    validation_passed = false;
                }
            }

            // Nr. 3 — the NB's Beendigung aufgrund fehlender Antwort, the same
            // PID under `BGM+Z90` (UTILMD AHB Strom 2.2 Kap. 8.10, `[713]`).
            // It ends the process its `SG6 RFF+TN` names and never opens one.
            if u.bgm().map(|b| b.document_code.as_str())
                == Some(mako_gpke::lf_abmeldung::BGM_BEENDIGUNG)
            {
                let tx = u.transactions();
                let first = tx.first();
                return Ok(LfAbmeldungCommand::ReceiveBeendigung {
                    sender: MarktpartnerCode::new(
                        u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                    ),
                    receiver: MarktpartnerCode::new(
                        u.receiver()
                            .and_then(|n| n.party_id.as_deref())
                            .unwrap_or(""),
                    ),
                    location_id: MaLo::new(first.and_then(|t| t.lokation()).unwrap_or("")),
                    document_date: u
                        .dtm()
                        .iter()
                        .find(|d| d.is_document_date())
                        .and_then(|d| d.value_str())
                        .unwrap_or("")
                        .to_owned(),
                    process_date: super::prozesstag(
                        super::sg4_dtm(first, edi_energy::utilmd_codes::dtm::ENDE_ZUM),
                        super::utilmd_sparte(u),
                    )?
                    .unwrap_or_default(),
                    message_ref: MessageRef::new(msg.message_ref()),
                    vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                    referenz_vorgangsnummer: first
                        .and_then(|t| {
                            t.references.iter().find(|r| {
                                r.qualifier
                                    == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER
                            })
                        })
                        .and_then(|r| r.reference.clone())
                        .unwrap_or_default(),
                    validation_passed,
                    validation_errors,
                });
            }

            Ok(LfAbmeldungCommand::ReceiveAnkuendigung {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                // 55007 announces a Zuordnungs**ende**: `DTM+93` „Ende zum",
                // the qualifier the UTILMD AHB marks Muss on this
                // Anwendungsfall. `DTM+92` is the Beginn of an Anmeldung and is
                // absent here, so reading it left every `E_0609` walk without
                // the date its Prüfschritte 30, 40, 85 and 120 compare against.
                process_date: super::prozesstag(
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::ENDE_ZUM,
                    ),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`GpkeBeendigungZuordnungWorkflow`].
///
/// Adapts inbound UTILMD PID 55010 (Anfrage zur Beendigung der Zuordnung,
/// NB → LFA) to a [`BeendigungZuordnungCommand::ReceiveAnfrage`]. The 55010 AHB
/// rulepack is authored, so `validate()` is a real MIG/AHB check.
#[must_use]
pub fn gpke_beendigung_zuordnung_registry() -> AdapterRegistry<GpkeBeendigungZuordnungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Beendigung-Zuordnung adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Beendigung-Zuordnung adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Beendigung-Zuordnung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            Ok(BeendigungZuordnungCommand::ReceiveAnfrage {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                // 55010 names a Zuordnungs**ende** — `DTM+93` Ende zum, the
                // qualifier the AHB marks Muss on this Anwendungsfall.
                process_date: super::prozesstag(
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::ENDE_ZUM,
                    ),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`mako_gpke::GpkeZuordnungsmeldungWorkflow`].
///
/// Adapts an inbound UTILMD 55036 / 55037 / 55038 (NB → LFN/LFA/LFZ) to
/// [`mako_gpke::ZuordnungsmeldungCommand::Empfangen`].
///
/// A Zuordnungs-Meldung has **no Antwortnachricht**, so nothing here derives a
/// response PID or a business deadline. What the adapter does have to carry is
/// the `SG4 STS+7` Grund: it is the whole content of a 55037/55038 — which of
/// `ZC8`/`ZD9`/`ZG6` ended the Zuordnung, which of `ZG5`/`ZG9`/`ZH0`/`ZH1`
/// cancelled it — and a supplier that drops it learns only that something
/// happened.
#[must_use]
pub fn gpke_zuordnungsmeldung_registry() -> AdapterRegistry<mako_gpke::GpkeZuordnungsmeldungWorkflow>
{
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Zuordnungsmeldung adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Zuordnungsmeldung adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Zuordnungsmeldung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            Ok(mako_gpke::ZuordnungsmeldungCommand::Empfangen {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                // `SG5 LOC+Z16` Marktlokation or `LOC+Z21` Tranche — both carry
                // a MaLo-ID, so one accessor covers the pair.
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                transaktionsgrund: u
                    .transactions()
                    .first()
                    .and_then(|t| t.transaktionsgrund())
                    .map(|g| g.grund)
                    .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                // `SG4 DTM+93` Zuordnungsende on a 55037, `DTM+92` on a 55038:
                // the German day the instant begins, as every process date.
                process_date: super::prozesstag(
                    u.transactions().first().and_then(|t| {
                        super::sg4_dtm(Some(t), edi_energy::utilmd_codes::dtm::ENDE_ZUM).or_else(
                            || super::sg4_dtm(Some(t), edi_energy::utilmd_codes::dtm::BEGINN_ZUM),
                        )
                    }),
                    super::utilmd_sparte(u),
                )?,
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`mako_gpke::GpkeKuendigungWorkflow`].
///
/// Adapts inbound UTILMD PID 55016 (Kündigung, LFN → LFA) to a
/// [`mako_gpke::KuendigungCommand::ReceiveKuendigung`]. The Kündigungstermin is `DTM+93`.
#[must_use]
pub fn gpke_kuendigung_registry() -> AdapterRegistry<mako_gpke::GpkeKuendigungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Kündigung adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Kündigung adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Kündigung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            Ok(mako_gpke::KuendigungCommand::ReceiveKuendigung {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.lokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                // The Kündigungstermin: `DTM+93` Ende zum.
                process_date: super::prozesstag(
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::ENDE_ZUM,
                    ),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default(),
                message_ref: MessageRef::new(msg.message_ref()),
                vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`GpkeAnkuendigungZuordnungLfWorkflow`].
///
/// Adapts inbound UTILMD PID 55607 (Ankündigung Zuordnung LF, NB → LFN) to an
/// [`AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung`].
///
/// AHB validation is performed inline; `validation_passed` is set accordingly.
/// The LFN ERP responds with a subsequent `SendAntwort` command, inside the
/// Antwortfrist `mako_fristen::antwort` publishes for the Prüfidentifikator.
#[must_use]
pub fn gpke_ankuendigung_zuordnung_lf_registry()
-> AdapterRegistry<GpkeAnkuendigungZuordnungLfWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Ankündigung Zuordnung LF adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Ankündigung Zuordnung LF adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Ankündigung Zuordnung LF adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (mut validation_passed, validation_errors) = super::ahb_verdict(msg);

            // ── PID 55607 — vacuous-validation guard ──────────────────────
            // PID 55607 (Ankündigung Zuordnung LF, NB → LFN) requires AHB
            // profile import before full validation is possible.
            // Guard against false positives from empty rule sets.
            if validation_passed {
                let has_ahb_rules = edi_energy::Pruefidentifikator::new(pid.as_u32())
                    .map(|edi_pid| {
                        edi_energy::registry::ReleaseRegistry::global()
                            .pid_has_ahb_rules(edi_energy::MessageType::Utilmd, edi_pid)
                    })
                    .unwrap_or(false);
                if !has_ahb_rules {
                    tracing::warn!(
                        pid = pid.as_u32(),
                        message_ref = msg.message_ref(),
                        "GPKE Ankündigung Zuordnung LF adapter: PID {} has no UTILMD AHB \
                         profile in the compiled profile set — import gap; \
                         vacuous validation forced to failed.",
                        pid.as_u32(),
                    );
                    validation_passed = false;
                }
            }

            Ok(AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                location_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.marktlokation())
                        .unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                // 55607 announces a Zuordnungs**beginn**: `DTM+92` „Beginn zum".
                process_date: super::prozesstag(
                    super::sg4_dtm(
                        u.transactions().first(),
                        edi_energy::utilmd_codes::dtm::BEGINN_ZUM,
                    ),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default(),
                fixed_term: super::strom_fixed_term(u, validation_passed)?,
                answer_due: None,
                message_ref: MessageRef::new(msg.message_ref()),
                vorgang: Box::new(super::lf_vorgangsdaten(u)?),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE PARTIN Kommunikationsdaten (PIDs 37000–37006) ───────────────────────

/// Build an [`AdapterRegistry`] for [`GpkePartinWorkflow`].
///
/// Handles all inbound PARTIN messages with PIDs 37000–37006 (Strom
/// Kommunikationsdaten). Produces [`KommunikationsdatenCommand::ReceivePartin`].
#[must_use]
pub fn gpke_partin_registry() -> AdapterRegistry<GpkePartinWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GPKE PARTIN adapter".into())
            })?;
            let AnyMessage::Partin(p) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE PARTIN adapter: expected PARTIN message (PIDs 37000–37006)".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE PARTIN adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            Ok(KommunikationsdatenCommand::ReceivePartin {
                pid,
                sender: MarktpartnerCode::new(
                    p.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                document_date: p
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE MSCONS Messwerte (PIDs 13002, 13005–13006) ──────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeMesswerteLieferungWorkflow`].
///
/// Handles inbound MSCONS metered-data messages from NB/MSB to LF. The
/// delivery location MaLo is extracted from the first SG5 NAD segment.
/// Produces [`MesswerteLieferungCommand::ReceiveMscons`].
#[must_use]
pub fn gpke_messwerte_registry() -> AdapterRegistry<GpkeMesswerteLieferungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Messwerte adapter".into(),
                )
            })?;
            let AnyMessage::Mscons(m) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Messwerte adapter: expected MSCONS message (PIDs 13002, 13005–13006)"
                        .into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Messwerte adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            // `SG6 LOC+172` is where the AHB puts the location — MSCONS AHB
            // 3.1g Kap. 11.2 gives `SG5 NAD` only DE 3035 = `DP`, with the
            // identifier in `LOC` DE 3225. Reading `NAD` first worked only
            // because mako's own renderer fills both; a conformant message
            // from a third party carries the MaLo in `LOC` alone, and the
            // empty location that produced is the field `edmd` refuses the
            // whole event on. `NAD` remains the fallback for the older use
            // cases that do carry it there.
            let location_id = mako_engine::types::MaLo::new(
                m.delivery_points()
                    .first()
                    .and_then(|dp| {
                        dp.time_series
                            .iter()
                            .find(|ts| ts.loc.qualifier == "172")
                            .and_then(|ts| ts.loc.location_id.as_deref())
                            .or(dp.nad.party_id.as_deref())
                    })
                    .unwrap_or(""),
            );
            // The readings, not just the fact that a delivery arrived.
            let (reads, undated) = super::mscons_intervals(m);
            let (zaehlerstaende, _) = super::mscons_zaehlerstaende(m);
            if undated > 0 {
                tracing::warn!(
                    pid = pid.as_u32(),
                    undated,
                    "MSCONS: readings skipped — neither SG10 DTM+163/164 nor DTM+7 in format 303",
                );
            }
            Ok(MesswerteLieferungCommand::ReceiveMscons {
                cancellation: None,
                pid,
                sender: MarktpartnerCode::new(
                    m.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                location_id,
                reads,
                zaehlerstaende,
                document_date: m
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
                // MSCONS AHB 3.2 ch. 11.2 p. 131 names the order in SG1.
                bestellung_ref: crate::orchestrator::market_reference::header_order_reference(
                    msg, "AGI",
                )
                .map(str::to_owned),
            })
        },
    ));
    registry
}

// ── GPKE Antwort auf Berechnungsformel (UTILTS 25010) ─────────────────────────

/// Build an [`AdapterRegistry`] for the NB's
/// [`mako_gpke::berechnungsformel::GpkeBerechnungsformelWorkflow`]: one
/// `E_0218` code per Zeitraum, read from `STS+E01++<code>:E_0218::<Zeitraum>`.
pub fn gpke_berechnungsformel_registry()
-> AdapterRegistry<mako_gpke::berechnungsformel::GpkeBerechnungsformelWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for the Berechnungsformel adapter".into(),
                )
            })?;
            let AnyMessage::Utilts(u) = msg else {
                return Err(EngineError::Deserialization(
                    "Berechnungsformel adapter: expected UTILTS".into(),
                ));
            };
            let (sender, receiver) = super::message_parties(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "formula answer requires unique NAD+MS and NAD+MR".into(),
                )
            })?;
            let answer = u.formula_answer().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected one 25010 SG5 with E_0218 decisions and its SG6 RFF+TN".into(),
                )
            })?;
            Ok(
                mako_gpke::berechnungsformel::FormelCommand::ReceiveAntwort {
                    sender: MarktpartnerCode::new(sender),
                    receiver: MarktpartnerCode::new(receiver),
                    reference: answer.original.to_owned(),
                    antworten: answer
                        .periods
                        .into_iter()
                        .map(
                            |(code, zeitraum_id)| mako_gpke::berechnungsformel::ZeitraumAntwort {
                                code: code.into(),
                                zeitraum_id,
                            },
                        )
                        .collect(),
                    message_ref: MessageRef::new(msg.message_ref()),
                },
            )
        },
    ));
    registry
}

// ── GPKE UTILTS Konfigurationsdaten (PIDs 11002, 11003, …) ───────────────────

/// Build an [`AdapterRegistry`] for [`GpkeUtiltsWorkflow`].
///
/// Handles inbound UTILTS configuration-data messages for GPKE Teil 3.
/// Produces [`UtiltsKonfigCommand::ReceiveUtilts`].
#[must_use]
pub fn gpke_utilts_registry() -> AdapterRegistry<GpkeUtiltsWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GPKE UTILTS adapter".into())
            })?;
            let AnyMessage::Utilts(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE UTILTS adapter: expected UTILTS message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE UTILTS adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            Ok(UtiltsKonfigCommand::ReceiveUtilts {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// A configuration complaint may cite a UTILTS document or transaction in SG1.
pub(crate) fn definition_references(
    msg: &AnyMessage,
) -> Option<mako_gpke::konfiguration_aenderung::DefinitionReferences> {
    let optional = |q| {
        if msg
            .segments()
            .iter()
            .any(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(q))
        {
            crate::orchestrator::market_reference::header_order_reference(msg, q)
                .map(|id| Some(id.to_owned()))
        } else {
            Some(None)
        }
    };
    Some(mako_gpke::konfiguration_aenderung::DefinitionReferences {
        overview: {
            let mut types =
                msg.segments()
                    .iter()
                    .filter(|s| s.tag == "FTX")
                    .filter_map(|s| match s.component_str(0, 0) {
                        Some("Z07" | "Z08") => Some(true),
                        Some("Z09" | "Z10") => Some(false),
                        _ => None,
                    });
            let one = types.next();
            if types.next().is_some() {
                return None;
            }
            one
        },
        document: optional("ACW")?,
        transaction: optional("TN")?,
    })
}

/// The single issued ORDERS addressed by the reply (ORDRSP AHB 1.1b ch. 4.4–4.7, 4.16; IFTSTA AHB 2.1 ch. 7.4–7.5).
pub(crate) fn configuration_order_reply_key(msg: &AnyMessage) -> Option<String> {
    let (respondent, requester) = super::message_parties(msg)?;
    let document = match msg {
        AnyMessage::Ordrsp(_) => {
            crate::orchestrator::market_reference::header_order_reference(msg, "ON")?
        }
        AnyMessage::Iftsta(m) => configuration_status(m)?.0,
        _ => return None,
    };
    (!document.is_empty()).then(|| {
        mako_gpke::konfiguration_aenderung::issued_order_key(requester, respondent, document)
    })
}

/// Extract the single SG15 AGI and the STS decision tree of an IFTSTA configuration status.
fn configuration_status(
    m: &edi_energy::messages::iftsta::IftstaMessage,
) -> Option<(&str, Option<&str>)> {
    let cni = super::wim::single_iftsta_segment(m, "CNI", None)?;
    let bgm = super::wim::single_iftsta_segment(m, "BGM", None)?;
    let status = super::wim::single_iftsta_segment(m, "STS", None)?;
    let pid = super::wim::single_iftsta_segment(m, "RFF", Some("Z13"))?;
    let reference = super::wim::single_iftsta_segment(m, "RFF", Some("AGI"))?;
    if !m.segments().windows(4).any(|s| {
        std::ptr::eq(&s[0], cni)
            && std::ptr::eq(&s[1], status)
            && std::ptr::eq(&s[2], pid)
            && std::ptr::eq(&s[3], reference)
    }) || status.component_str(0, 0) != Some("Z21")
    {
        return None;
    }
    // IFTSTA AHB 2.1 pp. 51–55; EBD 4.3 ch. 6.29.5–6 and 6.30.5–6, pp. 328–329, 334–335.
    match (
        pid.component_str(0, 1)?,
        bgm.component_str(0, 0)?,
        status.component_str(1, 0)?,
        status.component_str(2, 0),
        status.component_str(2, 1),
    ) {
        ("21043", "Z73", "Z44", Some("A01"), Some("E_0526"))
        | (
            "21043",
            "Z73",
            "Z32",
            Some("A01" | "A99"),
            Some("E_0528" | "E_0529" | "E_0535" | "E_0536"),
        )
        | ("21043", "Z73", "Z43", Some("A02"), Some("E_0528" | "E_0529" | "E_0535" | "E_0536"))
        | ("21043", "Z73", "Z13", Some("A01" | "A99"), Some("E_0529" | "E_0536"))
        | ("21043", "Z73", "Z14", Some("A02"), Some("E_0529" | "E_0536"))
        | ("21044", "Z72", "105", None, None) => {}
        ("21043", "Z73", "Z32", Some(code), Some("E_0526"))
            if code != "A01"
                && mako_pruefung::codes::lookup("E_0526", code)?.ist_zustimmung()
                    == Some(false) => {}
        _ => return None,
    }
    let original = reference.component_str(0, 1)?;
    (!original.trim().is_empty()).then_some((original, status.component_str(2, 1)))
}

/// Reads the SG2 AJT verdict or the SG15 status of an addressed configuration order.
#[must_use]
pub fn gpke_konfiguration_aenderung_registry() -> AdapterRegistry<GpkeKonfigurationAenderungWorkflow>
{
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let invalid = || {
                EngineError::Deserialization(
                    "expected a configuration reply with one addressed order and decision".into(),
                )
            };
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(invalid)?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| EngineError::Deserialization(e.to_string()))
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());
            match msg {
                AnyMessage::Iftsta(m) => {
                    let (_, tree) = configuration_status(m).ok_or_else(invalid)?;
                    let tree = tree.map(str::to_owned);
                    Ok(KonfigurationAenderungCommand::ReceiveIftsta {
                        pid,
                        tree,
                        message_ref,
                    })
                }
                AnyMessage::Ordrsp(o) => {
                    let (code, tree) = crate::ingest_dispatcher::order_answer_adjustment(msg)
                        .ok_or_else(invalid)?;
                    Ok(KonfigurationAenderungCommand::ReceiveOrdrsp {
                        ordrsp_pid: pid,
                        bgm: o.bgm().ok_or_else(invalid)?.document_code.to_owned(),
                        code: code.into(),
                        tree: tree.into(),
                        definition: definition_references(msg).ok_or_else(invalid)?,
                        message_ref,
                    })
                }
                _ => Err(invalid()),
            }
        },
    ));
    registry
}

// ── MSB side: ORDERS 17116 / 17004 / 17102 / 17113 ───────────────────────────

/// `NAD+MS` and the first `SG2 LOC` DE 3225 of an inbound ORDERS, with its
/// `BGM` DE 1004.
fn orders_head(o: &edi_energy::messages::orders::OrdersMessage) -> (String, String, String) {
    let sender = o
        .sender()
        .and_then(|n| n.party_id.as_deref())
        .unwrap_or("")
        .to_owned();
    let lokation = o
        .segments()
        .iter()
        .find(|s| s.tag == "LOC")
        .and_then(|s| s.component_str(1, 0))
        .unwrap_or("")
        .to_owned();
    let nummer = o
        .segments()
        .iter()
        .find(|s| s.tag == "BGM")
        .and_then(|s| s.component_str(1, 0))
        .unwrap_or("")
        .to_owned();
    (sender, lokation, nummer)
}

/// Build an [`AdapterRegistry`] for [`GpkeSperrungMsbWorkflow`]: the MSB's
/// copy of the NB's Anfrage Sperrung (ORDERS 17116) becomes
/// [`SperrungMsbCommand::ReceiveAnfrage`].
#[must_use]
pub fn gpke_sperrung_msb_registry() -> AdapterRegistry<GpkeSperrungMsbWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Sperrung MSB adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Sperrung MSB adapter: expected ORDERS 17116".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Sperrung MSB adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let (sender, lokation, dokumentennummer) = orders_head(o);
            let msb = o
                .receiver()
                .and_then(|n| n.party_id.as_deref())
                .unwrap_or("")
                .to_owned();
            Ok(SperrungMsbCommand::ReceiveAnfrage {
                pid,
                anfrage: AnfrageSperrung {
                    content_digest: super::msb_eingang::order_content_digest(o)?,
                    netzbetreiber: mako_engine::types::MarktpartnerCode::new(sender),
                    msb: mako_engine::types::MarktpartnerCode::new(msb),
                    malo: mako_engine::types::MaLo::new(lokation),
                    dokumentennummer,
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`GpkeDatenabrufMsbWorkflow`]: the MSB's
/// copy of an ORDERS 17004 / 17102 / 17113 becomes
/// [`DatenabrufMsbCommand::ReceiveAnfrage`].
#[must_use]
pub fn gpke_datenabruf_msb_registry() -> AdapterRegistry<GpkeDatenabrufMsbWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Datenabruf MSB adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Datenabruf MSB adapter: expected ORDERS 17004/17102/17113".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Datenabruf MSB adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let kopf = super::msb_eingang::orders_kopf(o);
            Ok(DatenabrufMsbCommand::ReceiveAnfrage {
                pid,
                anfrage: WerteAnfrage {
                    anfragender: mako_engine::types::MarktpartnerCode::new(kopf.sender),
                    empfaenger: mako_engine::types::MarktpartnerCode::new(kopf.empfaenger),
                    bgm: kopf.bgm,
                    leistung: kopf.leistung,
                    dokumentennummer: kopf.dokumentennummer,
                    lokation_id: kopf.lokation,
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE Datenabruf ORDRSP / Ablehnung (PIDs 19007, 19102, 19114) ────────────

/// Build an [`AdapterRegistry`] for [`GpkeDatenabrufWorkflow`].
///
/// The requesting side sends the ORDERS; the only inbound message is the
/// MSB's rejection ORDRSP. Produces [`DatenabrufCommand::ReceiveAblehnung`].
#[must_use]
pub fn gpke_datenabruf_registry() -> AdapterRegistry<GpkeDatenabrufWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Datenabruf adapter".into(),
                )
            })?;
            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Datenabruf adapter: expected ORDRSP message (PIDs 19007, 19102, 19114)"
                        .into(),
                ));
            };
            let ordrsp_pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Datenabruf adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            // FTX C108 free text — the fourth element (4451, 4453, C107, C108),
            // index 3 zero-based.
            let reason = o
                .segments()
                .iter()
                .find(|s| s.tag == "FTX")
                .and_then(|s| s.component_str(3, 0))
                .map(|s| s.to_owned());
            Ok(DatenabrufCommand::ReceiveAblehnung {
                complaint_answer: crate::orchestrator::metering_complaint::rejection(msg),
                ordrsp_pid,
                reason,
                message_ref: MessageRef::new(if ordrsp_pid.as_u32() == 19114 {
                    super::document_number(msg).unwrap_or_default()
                } else {
                    msg.message_ref()
                }),
            })
        },
    ));
    registry
}

// ── GPKE Geschäftsdatenanfrage (ORDERS 17132 → UTILMD / ORDRSP 19101) ────────

/// The Anfrage-Nummer a Geschäftsdatenanfrage message carries.
///
/// The ORDERS 17132 states it in `BGM` DE 1004; the answers echo it — the
/// UTILMD in `SG6 RFF+AAV` „Nummer der Anfrage" (UTILMD AHB Strom 2.2
/// Kap. 9.5), the ORDRSP 19101 in `SG1 RFF+ON` (ORDRSP AHB 1.1b Kap. 4.1.2,
/// Hinweis \[521\]). Empty when the message carries none.
#[must_use]
pub fn gda_anfrage_nummer(msg: &AnyMessage) -> String {
    let document = |number: &str| !number.trim().is_empty() && number.chars().count() <= 35;
    let qualifier = match msg {
        AnyMessage::Orders(_) => {
            let mut bgm = msg.segments().iter().filter(|s| s.tag == "BGM");
            return bgm
                .next()
                .and_then(|s| s.component_str(1, 0))
                .filter(|number| document(number) && bgm.next().is_none())
                .unwrap_or_default()
                .to_owned();
        }
        AnyMessage::Utilmd(_) => "AAV",
        AnyMessage::Ordrsp(_) => "ON",
        _ => return String::new(),
    };
    let mut references = msg
        .segments()
        .iter()
        .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier));
    let Some(number) = references.next().and_then(|s| s.component_str(0, 1)) else {
        return String::new();
    };
    if !document(number) || references.any(|s| s.component_str(0, 1) != Some(number)) {
        return String::new();
    }
    number.to_owned()
}

/// Both parties of the original ORDERS, in their original direction.
pub(super) fn gda_parties(msg: &AnyMessage) -> Option<(&str, &str)> {
    let (sender, receiver) = super::message_parties(msg)?;
    Some(if matches!(msg, AnyMessage::Orders(_)) {
        (sender, receiver)
    } else {
        (receiver, sender)
    })
}

/// The addressed Strom request an ORDERS or its answer names.
#[must_use]
pub fn gda_process_key(msg: &AnyMessage) -> String {
    use mako_gpke::geschaeftsdatenanfrage::{anfragender_key, netzbetreiber_key};
    let number = gda_anfrage_nummer(msg);
    let Some((requester, nb)) = gda_parties(msg) else {
        return String::new();
    };
    if number.is_empty() {
        return number;
    }
    match msg {
        AnyMessage::Orders(_) => netzbetreiber_key(requester, nb, &number),
        _ => anfragender_key(requester, nb, &number),
    }
}

/// Build an [`AdapterRegistry`] for [`GpkeGeschaeftsdatenanfrageWorkflow`].
///
/// - ORDERS **17132** (at the NB) → [`GdaCommand::ReceiveAnfrage`], with the
///   AHB verdict, `NAD+MS`/`NAD+MR` and the `SG2 LOC+172` Lokation.
/// - UTILMD **55035 / 55095 / 55060** (at the Anfragender) →
///   [`GdaCommand::ReceiveAntwort`].
/// - ORDRSP **19101** (at the Anfragender) → [`GdaCommand::ReceiveAblehnung`],
///   with the `SG2 AJT` code.
#[must_use]
pub fn gpke_geschaeftsdatenanfrage_registry() -> AdapterRegistry<GpkeGeschaeftsdatenanfrageWorkflow>
{
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Geschäftsdatenanfrage adapter".into(),
                )
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Geschäftsdatenanfrage adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());
            match msg {
                AnyMessage::Orders(o) => {
                    let (validation_passed, validation_errors) = super::ahb_verdict(msg);
                    let lokation_id = o
                        .segments()
                        .iter()
                        .find(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"))
                        .and_then(|s| s.component_str(1, 0))
                        .unwrap_or("")
                        .to_owned();
                    Ok(GdaCommand::ReceiveAnfrage {
                        pid,
                        anfrage: GdaAnfrage {
                            anfragender: MarktpartnerCode::new(
                                o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                            ),
                            netzbetreiber: MarktpartnerCode::new(
                                o.receiver()
                                    .and_then(|n| n.party_id.as_deref())
                                    .unwrap_or(""),
                            ),
                            lokation_id,
                            anfrage_nummer: MessageRef::new(gda_anfrage_nummer(msg)),
                            received_order_digest: Some(super::msb_eingang::order_content_digest(
                                o,
                            )?),
                        },
                        message_ref,
                        validation_passed,
                        validation_errors,
                    })
                }
                AnyMessage::Utilmd(_) => Ok(GdaCommand::ReceiveAntwort {
                    antwort_pid: pid,
                    message_ref,
                }),
                AnyMessage::Ordrsp(o) => {
                    let ajt = o.segments().iter().find(|s| s.tag == "AJT");
                    let element = |e: usize| {
                        ajt.and_then(|s| s.component_str(e, 0))
                            .filter(|c| !c.is_empty())
                            .map(str::to_owned)
                    };
                    // DE 4465 the code, DE 1082 the tree that defines it
                    // (`E_0441` to a LF, `E_0443` to a MSB).
                    Ok(GdaCommand::ReceiveAblehnung {
                        pid,
                        antwortcode: element(0),
                        codeliste: element(1),
                        message_ref,
                    })
                }
                _ => Err(EngineError::Deserialization(
                    "GPKE Geschäftsdatenanfrage adapter: expected ORDERS, UTILMD or ORDRSP".into(),
                )),
            }
        },
    ));
    registry
}

// ── GPKE Stornierung (PIDs 55022–55024) ───────────────────────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeStornierungWorkflow`].
///
/// Routes UTILMD Strom 55022 „Anfrage nach Stornierung" (LF → NB). The NB's
/// answer is a UTILMD of its own — 55023 Bestätigung / 55024 Ablehnung Anfrage
/// Stornierung, „zurück an den Absender" (UTILMD AHB Strom 2.2 Kap. 9.6) —
/// which the workflow queues and the UTILMD renderer writes.
///
/// `BGM` DE 1001 is read into the command because the answer repeats it
/// (Bedingung `[500]`: the category of the cancelled message).
///
/// **APERAK Frist:** 45 Minuten für eine UTILMD (APERAK AHB 1.1 Kap. 2.4.1).
#[must_use]
pub fn gpke_stornierung_registry() -> AdapterRegistry<GpkeStornierungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Stornierung adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Stornierung adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Stornierung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (mut validation_passed, validation_errors) = super::ahb_verdict(msg);
            // Vacuous-validation guard: warn if AHB profile not yet imported.
            if validation_passed {
                let has_ahb_rules = edi_energy::Pruefidentifikator::new(pid.as_u32())
                    .map(|edi_pid| {
                        edi_energy::registry::ReleaseRegistry::global()
                            .pid_has_ahb_rules(edi_energy::MessageType::Utilmd, edi_pid)
                    })
                    .unwrap_or(false);
                if !has_ahb_rules {
                    tracing::warn!(
                        pid = pid.as_u32(),
                        "GPKE Stornierung adapter: PID {} has no UTILMD AHB profile — \
                         validation was vacuous. Import the profile with `cargo xtask import-profiles`.",
                        pid.as_u32(),
                    );
                    validation_passed = false;
                }
            }
            Ok(GpkeStornierungCommand::ReceiveUtilmd {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                vorgang_id: MaLo::new(
                    u.transactions()
                        .first()
                        .and_then(|t| t.vorgangsnummer())
                        .unwrap_or(""),
                ),
                document_code: u
                    .bgm()
                    .map(|b| b.document_code.clone())
                    .unwrap_or_default(),
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE Anfrage Daten der individuellen Bestellung (PID 55555) ───────────────

/// Build an [`AdapterRegistry`] for [`GpkeAnfrageBestellungWorkflow`].
///
/// Routes UTILMD Strom messages with PID 55555 (GPKE Teil 4, BK6-22-024 Anlage 1d):
///
/// **Message format**: UTILMD Strom S2.x (`AnyMessage::Utilmd`).
/// **APERAK Frist:** 45 Minuten für eine UTILMD (APERAK AHB 1.1 Kap. 2.4.1).
///
/// The key fields extracted from the UTILMD message are:
/// - `pid` — must be 55555
/// - `sender` / `receiver` — from NAD+MS / NAD+MR party identifiers
/// - `vorgang_id` — from `SG4 IDE+24` DE 7402 (the queried order)
/// - `bearbeitungsstatus` — from `STS` DE 9015 qualifier (`"E07"` or `"E08"`)
/// - `document_date` — from `DTM+137`
#[must_use]
pub fn gpke_anfrage_bestellung_registry() -> AdapterRegistry<GpkeAnfrageBestellungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE AnfrageBestellung adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE AnfrageBestellung adapter: expected UTILMD message (PID 55555)".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE AnfrageBestellung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            // Vorgangsnummer from `IDE+24` DE 7402 — this one really is a
            // Vorgang reference, not a Lokations-ID.
            let vorgang_id = MaLo::new(
                u.transactions()
                    .first()
                    .and_then(|t| t.vorgangsnummer())
                    .unwrap_or(""),
            );

            // Bearbeitungsstatus from the first STS segment, element 0 (DE 9015).
            // Expected values: "E07" (known/confirmed Vorgang) or "E08" (unconfirmed).
            let bearbeitungsstatus = u
                .transactions()
                .first()
                .and_then(|t| t.sts.first())
                .and_then(|s| s.category.as_deref())
                .unwrap_or("")
                .to_owned();

            Ok(AnfrageBestellungCommand::ReceiveAnfrage {
                original_transaction: super::original_utilmd_transaction(u).map(str::to_owned),
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                vorgang_id,
                bearbeitungsstatus,
                document_date: u
                    .dtm()
                    .iter()
                    .find(|d| d.is_document_date())
                    .and_then(|d| d.value_str())
                    .unwrap_or("")
                    .to_owned(),
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── GPKE Sperrung NB — MSB response (ORDRSP 19118/19119) ─────────────────────

/// Build an [`AdapterRegistry`] for [`GpkeSperrungWorkflow`] (MSB → NB direction).
///
/// Routes ORDRSP 19118 (Bestätigung Anfrage Sperrung) and 19119 (Ablehnung
/// Anfrage Sperrung) from the MSB to the NB-side `gpke-sperrung` workflow via
/// [`SperrungCommand::ReceiveMsbAntwort`].
///
/// This is a **response adapter** — it is only used by the ingest dispatcher
/// to continue an existing NB-side process once the MSB answers the Anfrage
/// Sperrung (PID 17116).  It is distinct from [`gpke_sperrung_registry`] which
/// handles the inbound Sperrauftrag (PIDs 17115/17117).
///
/// **Loopback use**: in an integrated NB+MSB deployment (same MP-ID), the
/// outbox ORDRSP 19118/19119 emitted by the MSB side loops back via the
/// [`crate::ingest_dispatcher`] to complete the NB process.
#[must_use]
pub fn gpke_sperrung_msb_response_registry() -> AdapterRegistry<GpkeSperrungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Sperrung MSB-response adapter".into(),
                )
            })?;

            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Sperrung MSB-response adapter: expected ORDRSP message \
                     (PIDs 19118/19119)"
                        .into(),
                ));
            };
            let _ = o; // sender extracted below

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Sperrung MSB-response adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            // 19118 = Bestätigung (MSB confirms meter access).
            // 19119 = Ablehnung  (MSB cannot confirm meter access).
            let is_confirmed = pid.as_u32() == 19118;

            Ok(SperrungCommand::ReceiveMsbAntwort {
                pid,
                is_confirmed,
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── GPKE Sperrung NB — LF Stornierung (ORDCHG 39000) ─────────────────────────

/// Build an [`AdapterRegistry`] for ORDCHG 39000 routed to [`GpkeSperrungWorkflow`]
/// (NB side).
///
/// The LF cancels a pending Sperrauftrag with ORDCHG 39000 (Stornierung); `makod`
/// resumes the NB-side process with [`SperrungCommand::ReceiveStornierung`]. ORDCHG
/// carries no LOC — the process is correlated by the original order reference
/// (RFF+ON, the Belegnummer the 17115 spawn indexed the process under).
#[must_use]
pub fn gpke_sperrung_stornierung_registry() -> AdapterRegistry<GpkeSperrungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Sperrung Stornierung adapter".into(),
                )
            })?;
            let AnyMessage::Ordchg(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Sperrung Stornierung adapter: expected ORDCHG message (PID 39000)".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Sperrung Stornierung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            Ok(SperrungCommand::ReceiveStornierung {
                pid,
                sender: MarktpartnerCode::new(
                    o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── GPKE Sperrung LF side (ORDRSP 19116/19117 — NB → LF) ────────────────────

/// Adapt the addressed suspension order and cancellation replies at the LF.
#[must_use]
pub fn gpke_sperrung_lf_registry() -> AdapterRegistry<GpkeSperrungLfWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Sperrung LF adapter".into(),
                )
            })?;

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Sperrung LF adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());

            match msg {
                AnyMessage::Ordrsp(o) => {
                    let sender = MarktpartnerCode::new(
                        o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                    );
                    match pid.as_u32() {
                        // Bestätigung/Ablehnung of the LF's Sperrauftrag (ORDERS 17115).
                        19116 | 19117 => Ok(SperrungLfCommand::ReceiveOrdrsp {
                            pid,
                            is_confirmed: pid.as_u32() == 19116,
                            message_ref,
                            sender,
                            reason: None,
                        }),
                        // Bestätigung/Ablehnung of the LF's Stornierung (ORDCHG 39000).
                        19128 | 19129 => Ok(SperrungLfCommand::ReceiveStornoOrdrsp {
                            pid,
                            is_confirmed: pid.as_u32() == 19128,
                            message_ref,
                            sender,
                        }),
                        other => Err(EngineError::Deserialization(format!(
                            "GPKE Sperrung LF adapter: unexpected ORDRSP PID {other} \
                             (expected 19116/19117/19128/19129)"
                        ))),
                    }
                }
                AnyMessage::Iftsta(_) if pid.as_u32() == 21039 => {
                    suspension_status_report(msg, pid, message_ref)
                }
                _ => Err(EngineError::Deserialization(
                    "GPKE Sperrung LF adapter: expected ORDRSP (19116/19117/19128/19129) or \
                     IFTSTA (21039)"
                        .into(),
                )),
            }
        },
    ));
    registry
}

/// IFTSTA AHB 2.1 ch. 7.2, pp. 45–48. One report addresses one operation at one MaLo.
fn suspension_status_report(
    msg: &AnyMessage,
    pid: Pruefidentifikator,
    message_ref: MessageRef,
) -> Result<SperrungLfCommand, EngineError> {
    use mako_gpke::sperrung_lf::ExecutionStatus;
    let invalid = || {
        EngineError::Deserialization(
            "IFTSTA 21039 requires one addressed MaLo and a valid Z37/Z38 execution status".into(),
        )
    };
    let segments = msg.segments();
    let mut groups = segments.split(|segment| segment.tag == "CNI");
    let header = groups.next().ok_or_else(invalid)?;
    let transaction = groups.next().ok_or_else(invalid)?;
    if groups.next().is_some() {
        return Err(invalid());
    }
    let party = |role: &str| {
        let mut parties = header
            .iter()
            .filter(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(role));
        let id = parties.next()?.component_str(1, 0)?;
        (parties.next().is_none() && id.len() == 13 && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| MarktpartnerCode::new(id))
    };
    let mut locations = transaction
        .iter()
        .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"));
    let location = locations
        .next()
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let mut reports = transaction.iter().filter(|s| s.tag == "STS");
    let report = reports.next().ok_or_else(invalid)?;
    if locations.next().is_some() || reports.next().is_some() {
        return Err(invalid());
    }
    let (order_pid, outcome) = ExecutionStatus::from_sts(
        report.component_str(0, 0).ok_or_else(invalid)?,
        report.component_str(1, 0).ok_or_else(invalid)?,
        report.component_str(2, 0).ok_or_else(invalid)?,
        report.component_str(2, 1).ok_or_else(invalid)?,
    )
    .ok_or_else(invalid)?;
    if !super::ahb_verdict(msg).0 {
        return Err(invalid());
    }
    let timestamp = |scope: &[edifact::OwnedSegment], qualifier: &str| {
        let mut dates = scope
            .iter()
            .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier));
        let date = dates.next()?;
        let value = date.component_str(0, 1)?;
        if dates.next().is_some()
            || date.component_str(0, 2) != Some("303")
            || !value.ends_with("+00")
        {
            return None;
        }
        super::parse_dtm_datetime(value, Some("303"))
    };
    let document_at = timestamp(header, "137").ok_or_else(invalid)?;
    let outcome_at = if outcome == ExecutionStatus::Executed {
        // IFTSTA AHB 2.1 ch. 7.2, pp. 46–47: [77]/[80], [495], [931].
        timestamp(transaction, "293")
            .filter(|completed| *completed <= document_at)
            .ok_or_else(invalid)?
    } else {
        document_at
    };
    Ok(SperrungLfCommand::ReceiveIftsta {
        document_at,
        outcome_at,
        sender: party("MS").ok_or_else(invalid)?,
        receiver: party("MR").ok_or_else(invalid)?,
        location_id: MaLo::new(location),
        order_pid: Pruefidentifikator::new(order_pid).map_err(EngineError::Deserialization)?,
        outcome,
        pid,
        message_ref,
    })
}

// ── GPKE Allokationsliste — ORDRSP rejection (PIDs 19110/19115) ───────────────

/// Build an [`AdapterRegistry`] for [`GpkeAllokationslisteWorkflow`] (ORDRSP path).
///
/// Reads the refusal of a Gas 17110 or an April Strom 17114.
#[must_use]
pub fn gpke_allokationsliste_ordrsp_registry() -> AdapterRegistry<GpkeAllokationslisteWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Allokationsliste ORDRSP adapter".into(),
                )
            })?;

            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Allokationsliste ORDRSP adapter: expected ORDRSP message (PIDs 19110/19115)".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Allokationsliste ORDRSP adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let ajt = o.ajt().filter(|_| o.segments().iter().filter(|s| s.tag == "AJT").count() == 1)
                .ok_or_else(|| EngineError::Deserialization("the allocation rejection requires one SG2 AJT".into()))?;
            let valid = match pid.as_u32() {
                // ORDRSP AHB 1.1b ch. 4.2 p. 15; EBD 4.3 ch. 11.1.1 p. 696.
                19110 => ajt.ebd.as_deref() == Some("G_0001")
                    && mako_pruefung::codes::lookup(mako_pruefung::codes::EBD_ABONNEMENT_ALLOKATIONSLISTE, &ajt.antwortcode)
                        .is_some_and(|c| c.ist_zustimmung() == Some(false)),
                // ORDRSP AHB 1.1a ch. 4.2.2 p. 18; EBD 4.2 ch. 11.1.1 p. 696.
                19115 => o.assoc_code() == "1.4b" && o.bgm().is_some_and(|b| b.document_code == "Z23")
                    && ajt.ebd.as_deref() == Some("E_0800") && matches!(ajt.antwortcode.as_str(), "A01" | "A02" | "A03"),
                _ => false,
            };
            if !valid {
                return Err(EngineError::Deserialization(format!("ORDRSP {pid} requires its published allocation rejection")));
            }
            let reason = Some(ajt.antwortcode.clone());
            Ok(AllokationslisteCommand::ReceiveAblehnung {
                ordrsp_pid: pid,
                digest: super::message_content_digest(o.assoc_code(), o.segments())?,
                reason,
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── GPKE Allokationsliste — MSCONS data delivery (PIDs 13013/13014) ───────────

/// Build an [`AdapterRegistry`] for [`GpkeAllokationslisteWorkflow`] (MSCONS path).
///
/// Reads the BGM and business content of a Gas 13013 or Strom 13014.
#[must_use]
pub fn gpke_allokationsliste_mscons_registry() -> AdapterRegistry<GpkeAllokationslisteWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Allokationsliste MSCONS adapter".into(),
                )
            })?;

            let AnyMessage::Mscons(mscons) = msg else {
                return Err(EngineError::Deserialization(
                    "expected MSCONS 13013 or 13014".into(),
                ));
            };
            let document = super::document_number(msg).ok_or_else(|| {
                EngineError::Deserialization("the MSCONS needs one BGM document number".into())
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| EngineError::Deserialization(e.to_string()))
                .and_then(convert_pid)?;
            Ok(AllokationslisteCommand::NotifyDatenGeliefert {
                list: mako_gpke::allokationsliste::DeliveredList {
                    document: document.into(),
                    digest: super::message_content_digest(mscons.assoc_code(), mscons.segments())?,
                    pid,
                },
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── GPKE Ersatz-/Grundversorgung (PIDs 55013–55015) ───────────────────────────

/// Build an [`AdapterRegistry`] for [`mako_gpke::GpkeEogWorkflow`].
///
/// Adapts inbound UTILMD:
///
/// - **PID 55013** (Anmeldung / Zuordnung EOG, NB → LF) to
///   [`mako_gpke::EogCommand::ReceiveAnmeldung`] — the E/G responder side.
/// - **PIDs 55014/55015** (Bestätigung / Ablehnung, LF → NB) to
///   [`mako_gpke::EogCommand::ReceiveAntwort`] — resumes the NB initiator.
///
/// The Transaktionsgrund is read from the first `SG4 STS` with category `7`,
/// the Haushaltskunde flag from SG10 `CCI` Z15/Z18, and the response
/// Versorgungsart from SG10 `CCI+Z36` (ZC9/ZD0/ZE3). When the compiled AHB
/// rulepack for 55013–55015 is present the message is validated against it;
/// otherwise structural (MIG) validation applies and the vacuous AHB pass is
/// accepted with a warning (like the Gas twin 44013).
#[must_use]
pub fn gpke_eog_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<mako_gpke::GpkeEogWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for GPKE EoG adapter".into())
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE EoG adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE EoG adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let sender =
                MarktpartnerCode::new(u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""));
            let receiver = MarktpartnerCode::new(
                u.receiver()
                    .and_then(|n| n.party_id.as_deref())
                    .unwrap_or(""),
            );
            let first_tx = u.transactions().first();
            let location_id = MaLo::new(first_tx.and_then(|t| t.lokation()).unwrap_or(""));

            match pid.as_u32() {
                55013 => {
                    let (validation_passed, validation_errors) = super::ahb_verdict(msg);
                    match u.bgm().map(|b| b.document_code.as_str()) {
                        Some("Z89") => {
                            if !validation_passed {
                                return Err(EngineError::Deserialization(
                                    validation_errors.join(", "),
                                ));
                            }
                            let original =
                                super::original_utilmd_transaction(u).ok_or_else(|| {
                                    EngineError::Deserialization(
                                        "the final 55013 requires the original SG6 RFF+TN".into(),
                                    )
                                })?;
                            return Ok(mako_gpke::EogCommand::ReceiveAssignment {
                                original: original.to_owned(),
                                sender,
                                receiver,
                                location_id,
                                message_ref: MessageRef::new(msg.message_ref()),
                            });
                        }
                        Some("E01") => (),
                        _ => {
                            return Err(EngineError::Deserialization(
                                "55013 requires E01 or Z89".into(),
                            ));
                        }
                    }
                    // `SG4 STS+7` DE 9013 — the Grund rides `C556`, not DE 4405;
                    // the 55014/55015 restate it (UTILMD AHB Strom 2.2 Kap.
                    // 8.6, S. 125–126).
                    let transaktionsgrund = first_tx
                        .and_then(|t| t.transaktionsgrund())
                        .map(|g| g.grund)
                        .unwrap_or_default();
                    Ok(mako_gpke::EogCommand::ReceiveAnmeldung {
                        pid,
                        sender,
                        receiver,
                        location_id,
                        document_date: u
                            .dtm()
                            .iter()
                            .find(|d| d.is_document_date())
                            .and_then(|d| d.value_str())
                            .unwrap_or("")
                            .to_owned(),
                        process_date: super::prozesstag(
                            first_tx.and_then(|t| {
                                t.dtm
                                    .iter()
                                    .find(|d| d.qualifier == "92" || d.qualifier == "163")
                            }),
                            super::utilmd_sparte(u),
                        )?
                        .unwrap_or_default(),
                        message_ref: MessageRef::new(msg.message_ref()),
                        transaktionsgrund,
                        // SG10 CCI Z15/Z18 household indicator (best-effort).
                        haushaltskunde: super::extract_haushaltskunde(u.segments()),
                        // `SG4 IDE+24` — the number the 55014/55015 restates
                        // in `SG6 RFF+TN`.
                        vorgangsnummer: first_tx
                            .and_then(|t| t.vorgangsnummer())
                            .map(ToOwned::to_owned),
                        // `SG12 NAD+Z67` Informativer Kundenname des NB (Kann).
                        kunde_name: first_tx.and_then(|t| t.party("Z67")).map(|p| {
                            mako_gpke::eog::InformativerKundenname {
                                namensformat: p.nad.name_format.clone(),
                                teile: p.name_parts.clone(),
                            }
                        }),
                        validation_passed,
                        validation_errors,
                        received_at,
                    })
                }
                55014 | 55015 => Ok(mako_gpke::EogCommand::ReceiveAntwort {
                    response_pid: pid,
                    accepted: pid.as_u32() == 55014,
                    // SG10 CCI+Z36 Versorgungsart (ZC9/ZD0/ZE3). When absent
                    // marktd defaults to Ersatzversorgung (§38 ipso iure).
                    versorgungsart: super::extract_versorgungsart(u.segments())
                        .and_then(|c| mako_gpke::Versorgungsart::from_code(&c)),
                    // The E/G's Bilanzkreis — the Produktpaket `SG8 SEQ+Z79`
                    // product `9991000002082`, value in `CAV+ZV4`, Muss on the
                    // 55014 (UTILMD AHB Strom 2.2 Kap. 8.6, S. 129–130). A
                    // 55015 carries none.
                    bilanzkreis: first_tx
                        .and_then(|t| t.bilanzkreis())
                        .map(ToOwned::to_owned),
                    reason: None,
                    // `SG4 STS+E01` — the E/G's `E_0615` code and its list.
                    antwort: first_tx.and_then(|t| t.antwort()).map(|a| {
                        mako_engine::envelope::Antwortcode::new(a.code.clone(), a.codeliste.clone())
                    }),
                }),
                other => Err(EngineError::Deserialization(format!(
                    "GPKE EoG adapter: unexpected PID {other} (expected 55013–55015)"
                ))),
            }
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for [`mako_gpke::GpkeStammdatenaenderungWorkflow`].
///
/// Adapts inbound UTILMD GPKE Teil 4 Stammdatenänderung:
/// - an **Änderung** PID → [`mako_gpke::StammdatenCommand::ReceiveAenderung`]
///   (the Berechtigter applies MaLo attribute changes and answers).
/// - a **Rückmeldung** PID → [`mako_gpke::StammdatenCommand::ReceiveRueckmeldung`]
///   (resumes a change we initiated).
///
#[must_use]
pub fn gpke_stammdaten_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<mako_gpke::GpkeStammdatenaenderungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Stammdaten adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Stammdaten adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Stammdaten adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let sender =
                MarktpartnerCode::new(u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""));
            let receiver = MarktpartnerCode::new(
                u.receiver()
                    .and_then(|n| n.party_id.as_deref())
                    .unwrap_or(""),
            );
            let first_tx = u.transactions().first();
            let location_id = MaLo::new(first_tx.and_then(|t| t.lokation()).unwrap_or(""));
            // `SG4 DTM+157` „Änderung zum" — the Stammdatenänderung's own date,
            // and what makod's renderer writes for this PID family. `163` is an
            // MSCONS qualifier and appears in no UTILMD Anwendungsfall.
            let aenderungsdatum = if pid.as_u32() == 55_691 {
                String::new()
            } else {
                super::prozesstag(
                    super::sg4_dtm(first_tx, edi_energy::utilmd_codes::dtm::AENDERUNG_ZUM),
                    super::utilmd_sparte(u),
                )?
                .unwrap_or_default()
            };

            let pid_u32 = pid.as_u32();
            if mako_gpke::is_rueckmeldung_pid(pid_u32) {
                // Resume our initiated change — the Rückmeldung reports A01/A02.
                // `SG4 STS+E01++<code>:<Codeliste>` — the code rides `C556`
                // DE 9013, which `antwort()` reads; DE 4405 is another
                // catalogue's status and never holds it.
                let release = msg
                    .detect_release()
                    .map_err(|e| EngineError::Deserialization(e.to_string()))?;
                // UTILMD AHB Strom 2.2 ch. 9.1.4 assigns 55692's three trees
                // by the answering MP-ID's dated Marktrolle ([5], [9], [99]).
                let expected = if pid_u32 == 55692 {
                    msg.partner_context()
                        .and_then(|parties| match parties.sender.role.as_deref()? {
                            "LF" => Some("E_0408"),
                            "MSB" => Some("E_0409"),
                            "ÜNB" => Some("E_0572"),
                            _ => None,
                        })
                        .map(str::to_owned)
                } else {
                    crate::edifact_renderer::column_fixed_codeliste(release, pid_u32)
                };
                let code = u
                    .single_answer()
                    .filter(|answer| expected.is_some() && answer.codeliste == expected)
                    .map(|answer| answer.code.as_str());
                let qualitaet = match code {
                    Some("A01") => mako_gpke::Qualitaet::Uebernommen,
                    Some("A02") => mako_gpke::Qualitaet::UebernommenMitKorrektur,
                    _ => return Err(EngineError::Deserialization(
                        "a Stammdaten quality reply requires its SG4 STS+E01 decision A01 or A02"
                            .into(),
                    )),
                };
                return Ok(mako_gpke::StammdatenCommand::ReceiveRueckmeldung {
                    response_pid: pid,
                    qualitaet,
                });
            }

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            // Build the MaLo attribute patch. `TM`-carried attributes
            // (Bilanzierungsmethode, Fallgruppe) plus the SG8 `SEQ`/SG10
            // `CCI`/`CAV`-carried attributes (Netzebene, Energierichtung,
            // Regelzone, Bilanzierungsgebiet). Each extractor is best-effort —
            // absent segments simply leave that column untouched (COALESCE).
            let segs = u.segments();
            let mut patch = serde_json::Map::new();
            if let Some(b) = extract_bilanzierungsmethode(segs) {
                patch.insert("bilanzierungsmethode".into(), b.into());
            }
            if let Some(f) = extract_fallgruppe(segs) {
                patch.insert("fallgruppe".into(), f.into());
            }
            if let Some(n) = super::extract_netzebene(segs) {
                patch.insert("netzebene".into(), n.into());
            }
            if let Some(e) = super::extract_energierichtung(segs) {
                patch.insert("energierichtung".into(), e.into());
            }
            if let Some(r) = super::extract_regelzone(segs) {
                patch.insert("regelzone".into(), r.into());
            }
            if let Some(bg) = super::extract_bilanzierungsgebiet(segs) {
                patch.insert("bilanzierungsgebiet".into(), bg.into());
            }
            if let Some(fs) = super::extract_fernsteuerbarkeit(segs) {
                patch.insert("fernsteuerbar".into(), fs.into());
            }
            if let Some(am) = super::extract_abwicklungsmodell(segs) {
                patch.insert("abwicklungsmodell".into(), am.into());
            }
            if let Some(sk) = super::extract_steuerkanal(segs) {
                patch.insert("steuerkanal".into(), sk.into());
            }
            if let Some(fsb) = super::extract_ist_fernschaltbar(segs) {
                patch.insert("ist_fernschaltbar".into(), fsb.into());
            }
            if let Some(n) = super::extract_tr_nutzung(segs) {
                patch.insert("nutzung".into(), n.into());
            }
            if let Some(v) = super::extract_tr_verbrauchsart(segs) {
                patch.insert("verbrauchsart".into(), v.into());
            }
            if let Some(kp) = super::extract_sr_konfigurationsprodukte(segs) {
                patch.insert("konfigurationsprodukte".into(), kp);
            }
            if let Some(msb) = super::extract_zugeordneter_msb(segs) {
                patch.insert("zugeordneter_msb".into(), msb.into());
            }

            let [transaction] = u.transactions() else {
                return Err(EngineError::Deserialization(
                    "the Änderung requires one SG4 transaction".into(),
                ));
            };
            let vorgangsnummer = transaction
                .vorgangsnummer()
                .filter(|v| transaction.ide.qualifier == "24" && !v.trim().is_empty())
                .ok_or_else(|| {
                    EngineError::Deserialization("the Änderung requires its SG4 IDE+24".into())
                })?
                .to_owned();
            let paket = if pid_u32 == 55_691 {
                patch.clear();
                Some(Box::new(mako_markt::repository::PaketChange {
                    changes: mako_markt::paket_assignment::decode_paket_changes(u)
                        .map_err(|e| EngineError::Deserialization(e.to_string()))?,
                    origin: None,
                }))
            } else {
                None
            };
            Ok(mako_gpke::StammdatenCommand::ReceiveAenderung {
                vorgangsnummer,
                pid,
                sender,
                receiver,
                location_id,
                aenderungsdatum,
                patch: serde_json::Value::Object(patch),
                paket,
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
                received_at,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the **LF's answer** to the NB's own
/// Ankündigung der Beendigung der Zuordnung (UTILMD 55008 / 55009 on a 55007).
///
/// Runs on the **NB** and produces
/// [`mako_gpke::NbLieferendeCommand::ReceiveAntwort`]. `received_at` decides
/// whether the answer was „fristgerecht" (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3).
#[must_use]
pub fn gpke_nb_lieferende_antwort_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<mako_gpke::GpkeNbLieferendeWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for the NB-Lieferende answer adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "NB-Lieferende answer adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "NB-Lieferende answer adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let tx = u.transactions();
            let vorgang = tx.first();
            Ok(mako_gpke::NbLieferendeCommand::ReceiveAntwort {
                response_pid: pid,
                antwort: vorgang.and_then(|t| t.antwort()).map(|a| {
                    mako_engine::envelope::Antwortcode::new(a.code.clone(), a.codeliste.clone())
                }),
                // `FTX+ACB` — „Der Grund der Ablehnung ist anzugeben" (Nr. 2).
                reason: vorgang.and_then(|t| {
                    t.ftx
                        .iter()
                        .find(|f| f.qualifier == "ACB")
                        .and_then(|f| f.text.clone())
                }),
                response_ref: MessageRef::new(msg.message_ref()),
                received_at,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the **LFA's answer** to the NB's Anfrage
/// zur Beendigung der Zuordnung (UTILMD 55011 / 55012).
///
/// The counterpart of [`gpke_beendigung_zuordnung_registry`], which adapts the
/// 55010 for the LFA. This one runs on the **NB** and produces
/// [`mako_gpke::BeendigungZuordnungCommand::ReceiveAntwort`].
///
/// The Antwortcode is what matters: `E_0623` Prüfschritt 50 asks whether the
/// Widerspruch was `A30`, and Prüfschritt 40 whether there was one at all. The
/// **Cluster** decides that, not the response PID — an LFA that answers 55012
/// with a Zustimmungscode has contradicted itself, and `mako-pruefung`
/// escalates rather than guessing.
#[must_use]
pub fn gpke_beendigung_zuordnung_antwort_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<GpkeBeendigungZuordnungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for the Beendigung-Zuordnung answer adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "Beendigung-Zuordnung answer adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "Beendigung-Zuordnung answer adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let tx = u.transactions();
            let vorgang = tx.first();
            let antwort = vorgang.and_then(|t| t.antwort());
            let antwortcode = antwort.map(|a| a.code.clone()).ok_or_else(|| {
                EngineError::Deserialization(
                    "the answer to an Anfrage zur Beendigung der Zuordnung carries no \
                     SG4 STS+E01 — the AHB marks it Muss, and E_0624's Cluster is what \
                     decides whether the Zuordnung was released"
                        .into(),
                )
            })?;
            // The Cluster, resolved against `E_0624`, and not the response PID:
            // the code is the substance and the PID only its envelope.
            let zustimmung = mako_pruefung::codes::lookup(
                mako_pruefung::codes::EBD_BEENDIGUNG_ZUORDNUNG,
                &antwortcode,
            )
            .is_some_and(|c| c.cluster == mako_pruefung::codes::Cluster::Zustimmung);

            Ok(mako_gpke::BeendigungZuordnungCommand::ReceiveAntwort {
                received_at,
                response_pid: pid,
                antwortcode,
                zustimmung,
                // `FTX+ACB` — „Hierbei übermittelt der LFA eine Begründung für
                // den Widerspruch", which the NB restates on its own Ablehnung.
                grund: vorgang.and_then(|t| {
                    t.ftx
                        .iter()
                        .find(|f| f.qualifier == "ACB")
                        .and_then(|f| f.text.clone())
                }),
                // **Fall b** — the LFA agreed to an earlier Zuordnungsende and
                // „teilt sein Lieferendedatum in der Antwort mit" (`A34`).
                zuordnungsende: super::prozesstag(
                    super::sg4_dtm(vorgang, edi_energy::utilmd_codes::dtm::ENDE_ZUM),
                    super::utilmd_sparte(u),
                )?,
            })
        },
    ));
    registry
}
