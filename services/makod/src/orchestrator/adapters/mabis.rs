//! MaBiS adapter registries.
//!
//! Split out of the flat `adapters` module; shared helpers live in `super`.

use super::*;
use edi_energy::{UtilmdTransaction, messages::utilmd::UtilmdMessage};
use mako_mabis::listenabgleich::ListContext;
use mako_mabis::{
    AbonnementVorgang, AnforderungCommand, BillingCommand, CCI_BEZEICHNUNG_SUMMENZEITREIHE,
    CCI_KLASSENTYP_VERANTWORTLICHER, ListenabgleichCommand, MabisAnforderungWorkflow,
    MabisListenabgleichWorkflow, MabisProfilWorkflow, MabisZpLifecycleWorkflow, ProfilCommand,
    ZP_FAMILIEN, ZpLifecycleCommand, ZpSerie, ZpVorgang,
};
// ── MABIS Bilanzkreisabrechnung (PID 13003) ───────────────────────────────────

/// The `CCYYMM` Bilanzierungsmonat at the head of a `DTM` value.
///
/// The value is a wire string a counterparty controls. `str::get` is what makes
/// this safe: a byte length of six says nothing about char boundaries, and a
/// UNOC:3 interchange can put a multi-byte character in the sixth position, so
/// a naive `&raw[..6]` panics the ingest task on a malformed message. An
/// unusable date yields the empty period, which is what the callers already
/// fall back to.
fn billing_period_head(raw: &str) -> BillingPeriod {
    BillingPeriod::new(raw.get(..6).unwrap_or(""))
}

/// Read one BIKO status report or rejection.
#[must_use]
pub fn mabis_registry() -> AdapterRegistry<MabisBillingWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        // Accept all FVs.
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for MABIS adapter".into())
            })?;
            match msg {
                AnyMessage::Iftsta(_) => build_mabis_iftsta_command(msg),
                _ => Err(EngineError::Deserialization(
                    "MABIS: MSCONS billing commands must be constructed via the \
                     aggregation layer, not directly from a single EDIFACT message"
                        .into(),
                )),
            }
        },
    ));
    registry
}

/// Extract the record-only `MaBiS` clearing list for the participant receiving it.
#[must_use]
pub fn mabis_clearingliste_registry() -> AdapterRegistry<MabisClearinglisteWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Clearingliste adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Clearingliste adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Clearingliste adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            // ── Field extraction ──────────────────────────────────────────
            let document_date_str = u
                .dtm()
                .iter()
                .find(|d| d.is_document_date())
                .and_then(|d| d.value_str())
                .unwrap_or("")
                .to_owned();

            let billing_period = u
                .dtm()
                .iter()
                .find(|d| d.qualifier == "157")
                .and_then(|d| d.value_str())
                .map(billing_period_head)
                .unwrap_or_else(|| BillingPeriod::new(""));

            Ok(ClearinglisteCommand::ReceiveClearingliste {
                pid,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                billing_period,
                document_date: document_date_str,
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── MaBiS-ZP lifecycle (UTILMD Aktivierung/Deaktivierung) ─────────────────────

// UTILMD Strom AHB 2.2 ch. 13.16 pp. 933–934 [594], [662].
fn assignment_names_both_series(
    tx: &edi_energy::UtilmdTransaction,
    first: &str,
    second: Option<&str>,
) -> bool {
    let mut points = std::collections::BTreeSet::new();
    let mut series = std::collections::BTreeSet::new();
    for group in tx
        .sequences
        .iter()
        .filter(|g| g.seq.action.as_deref() == Some("Z22"))
    {
        let mut references = group.references.iter().filter(|r| r.qualifier == "AVE");
        let mut kinds = group
            .characteristics
            .iter()
            .filter(|c| c.cci.characteristic_id.as_deref() == Some("ZB4"))
            .flat_map(|c| &c.values);
        let Some(point) = references.next().and_then(|r| r.reference.as_deref()) else {
            return false;
        };
        let Some(kind) = kinds.next().and_then(|v| v.value_code.as_deref()) else {
            return false;
        };
        if references.next().is_some()
            || kinds.next().is_some()
            || !points.insert(point)
            || !series.insert(kind)
        {
            return false;
        }
    }
    points.len() == 2
        && points.contains(first)
        && second.is_some_and(|p| points.contains(p))
        && series.contains("ZA5")
        && series.contains("ZF1")
}

/// Build an [`AdapterRegistry`] for [`MabisZpLifecycleWorkflow`].
///
/// Converts an inbound UTILMD carrying one of the lifecycle Anfrage PIDs into
/// [`ZpLifecycleCommand::ReceiveAnfrage`]. The PID→family mapping lives in
/// `mako_mabis::zp_lifecycle`; this adapter only extracts fields.
///
/// The original IDE scopes both `Z15` points on 55235/55236 and one point on the other requests.
#[must_use]
pub fn mabis_zp_lifecycle_registry(
    aktiviert: Option<ZpSerie>,
) -> AdapterRegistry<MabisZpLifecycleWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS-ZP lifecycle adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS-ZP lifecycle adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS-ZP lifecycle adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            let document_date = u
                .dtm()
                .iter()
                .find(|d| d.is_document_date())
                .and_then(|d| d.value_str())
                .unwrap_or("")
                .to_owned();

            let billing_period = billing_period_head(&document_date);

            // 55062/55063 are shared by eleven Summenzeitreihen, so the PID
            // alone does not say what was activated. The Aktivierung 55062
            // carries the discriminator: `SG10 CCI+++ZB4 / CAV` DE 7111 names
            // the Summenzeitreihe and `SG10 CCI+6` DE 7037 the responsible role
            // (UTILMD AHB Strom 2.2 Kap. 13.1, S. 835–836). The Deaktivierung 55063
            // carries neither, so it takes the series the caller read off the
            // MaBiS-ZP's activation (`aktiviert`). Nothing is guessed: there are
            // eleven wrong answers.
            let vorgang = zp_vorgang_for_pid(pid.as_u32()).ok_or_else(|| {
                EngineError::Deserialization(format!(
                    "MaBiS-ZP lifecycle adapter: PID {pid} is not a lifecycle Anfrage"
                ))
            })?;
            let serie = zp_serie_from_utilmd(msg, pid.as_u32(), aktiviert)?;

            let [transaction] = u.transactions() else {
                return Err(EngineError::Deserialization(
                    "MaBiS-ZP request requires one transaction".into(),
                ));
            };
            if transaction.ide.qualifier != "24" {
                return Err(EngineError::Deserialization(
                    "MaBiS-ZP request requires IDE+24".into(),
                ));
            }
            let (requester, respondent) = super::message_parties(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "MaBiS-ZP request requires both addressed parties".into(),
                )
            })?;
            let mut locations = transaction
                .locations
                .iter()
                .filter(|l| l.qualifier == "Z15");
            let primary = locations
                .next()
                .and_then(|l| l.location_id.as_deref())
                .unwrap_or_default();
            let related_point = locations.next().and_then(|l| l.location_id.clone());
            if locations.next().is_some() {
                return Err(EngineError::Deserialization(
                    "too many Z15 points in a MaBiS-ZP request".into(),
                ));
            }
            if pid.as_u32() == 55235
                && !assignment_names_both_series(transaction, primary, related_point.as_deref())
            {
                return Err(EngineError::Deserialization(
                    "55235 requires one SG8 description for each Z15, naming NZR and NGZ".into(),
                ));
            }
            let original = mako_mabis::zp_lifecycle::ZpRequestReference {
                related_point,
                document: super::document_number(msg).unwrap_or_default().into(),
                transaction: transaction.vorgangsnummer().unwrap_or_default().into(),
            };
            Ok(ZpLifecycleCommand::ReceiveAnfrage {
                original,
                pid,
                serie,
                vorgang,
                mabis_zp_id: primary.to_owned(),
                sender: MarktpartnerCode::new(requester),
                receiver: MarktpartnerCode::new(respondent),
                billing_period,
                document_date,
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the **Antwort** leg of the MaBiS-ZP
/// lifecycle.
///
/// Prozessschritt 2 of every Use-Case in the family: the answering party — the
/// BIKO, or the benachbarter NB on the Netzzeitreihe axis — returns
/// „angenommen oder abgelehnt" to an Anfrage this participant sent
/// (BK6-24-174 Anlage 3 Kap. 5.2.2 / 10.4.2 / 17.3.3.1.2 Nr. 2). Separate from
/// [`mabis_zp_lifecycle_registry`] because it builds a different command from
/// different segments, the way the ORDRSP Ablehnung is separate from the ORDERS
/// Anforderung.
///
/// # What it reads
///
/// `SG4 STS+E01` carries both halves of the answer: DE 9013 the Antwortcode and
/// DE 1131 the **Codeliste** it is drawn from. Neither alone decides anything —
/// the same code means opposite things in two trees — so the Cluster is
/// resolved from the pair through `mako_mabis::zp_antwort_ist_zustimmung`, and
/// an unresolvable pair is refused rather than defaulted.
///
/// Defaulting is not the safe direction here: reading an uncatalogued code as
/// an Ablehnung closes a Bilanzkreisabrechnung's MaBiS-Zählpunkt as refused
/// when the BIKO in fact activated it, and the Summenzeitreihe that never
/// arrives is the only symptom. A refusal dead-letters, which is visible.
///
/// The Begründung an Ablehnung must carry travels in `FTX+ACB`.
#[must_use]
pub fn mabis_zp_lifecycle_antwort_registry() -> AdapterRegistry<MabisZpLifecycleWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for the MaBiS-ZP Antwort adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS-ZP Antwort adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS-ZP Antwort adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let tx = u.transactions();
            let vorgang = tx.first().filter(|t| {
                tx.len() == 1
                    && t.sts
                        .iter()
                        .filter(|s| s.category.as_deref() == Some("E01"))
                        .count()
                        == 1
            });
            let antwort = vorgang.and_then(|t| t.antwort()).ok_or_else(|| {
                EngineError::Deserialization(format!(
                    "MaBiS-ZP Antwort adapter: PID {pid} carries no SG4 STS+E01 — the \
                     Antwortcode and its Codeliste are what say whether the MaBiS-ZP \
                     was activated"
                ))
            })?;

            let ebd = antwort.codeliste.clone().ok_or_else(|| {
                EngineError::Deserialization(format!(
                    "MaBiS-ZP Antwort adapter: PID {pid} states no SG4 STS+E01 DE 1131 — \
                     the Antwortcode '{}' names no Entscheidungsbaum, and the MaBiS-ZP \
                     answers are read out of sixteen different ones",
                    antwort.code
                ))
            })?;

            let bestaetigt = mako_mabis::zp_antwort_ist_zustimmung(&ebd, &antwort.code)
                .ok_or_else(|| {
                    EngineError::Deserialization(format!(
                        "MaBiS-ZP Antwort adapter: '{}' is not a code {ebd} publishes in \
                         `mako_pruefung::mabis::codes`, so whether PID {pid} activated or \
                         refused the MaBiS-ZP cannot be read — and a guess settles a \
                         Bilanzkreisabrechnung either way",
                        antwort.code
                    ))
                })?;

            // `FTX+ACB` — the Begründung the Festlegung requires on an
            // Ablehnung („erfolgt diese mit einer Begründung").
            let grund = vorgang.and_then(|t| {
                t.ftx
                    .iter()
                    .find(|f| f.qualifier == "ACB")
                    .and_then(|f| f.text.clone())
            });

            Ok(ZpLifecycleCommand::ReceiveAntwort {
                code: antwort.code.clone(),
                pid,
                bestaetigt,
                grund,
                ebd,
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── MaBiS Anforderungen (ORDERS 17201–17208) ─────────────────────────────────

/// Build an [`AdapterRegistry`] for [`MabisAnforderungWorkflow`].
///
/// Converts an inbound ORDERS carrying a MaBiS Anforderung PID into
/// [`AnforderungCommand::ReceiveAnforderung`].
///
/// The header IMD identifies Start Abo, Ende Abo or ohne Abo (ORDERS AHB 1.1b ch. 5.1–5.4).
#[must_use]
pub fn mabis_anforderung_registry() -> AdapterRegistry<MabisAnforderungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Anforderung adapter".into(),
                )
            })?;

            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Anforderung adapter: expected ORDERS message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Anforderung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            // ORDERS AHB 1.1b ch. 5.1–5.4, pp. 117–125: IMD DE 7081 identifies the subscription operation.
            let mut modes = o
                .segments()
                .iter()
                .take_while(|s| !matches!(s.tag.as_ref(), "RFF" | "NAD" | "LIN"))
                .filter(|s| s.tag == "IMD");
            let mode = modes
                .next()
                .and_then(|s| s.component_str(1, 0))
                .filter(|_| modes.next().is_none());
            let vorgang = match mode {
                Some("Z01") => AbonnementVorgang::Bestellung,
                Some("Z02") => AbonnementVorgang::Abbestellung,
                Some("Z03") => AbonnementVorgang::OhneAbo,
                _ => {
                    return Err(EngineError::Deserialization(
                        "MaBiS order requires a single header IMD subscription mode".into(),
                    ));
                }
            };

            let segments = o.segments();
            let field =
                |tag: &str, qualifier: &str, element| -> Result<Option<String>, EngineError> {
                    let mut values = segments
                        .iter()
                        .filter(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier));
                    let Some(segment) = values.next() else {
                        return Ok(None);
                    };
                    segment
                        .component_str(element, if element == 0 { 1 } else { 0 })
                        .filter(|v| !v.is_empty() && values.next().is_none())
                        .map(|v| Some(v.to_owned()))
                        .ok_or_else(|| {
                            EngineError::Deserialization(format!(
                                "ambiguous or empty {tag}+{qualifier}"
                            ))
                        })
                };
            let date = field("DTM", "203", 0)?
                .map(|date| {
                    edifact::DtmValue::parse(&date, "303")
                        .and_then(|v| v.to_offset_date_time())
                        .map(mako_fristen::berlin_date)
                        .map(|d| d.to_string())
                        .map_err(|_| EngineError::Deserialization("invalid DTM+203".into()))
                })
                .transpose()?;
            let document = document_number(msg).ok_or_else(|| {
                EngineError::Deserialization("MaBiS order requires a unique BGM document".into())
            })?;
            Ok(AnforderungCommand::ReceiveAnforderung {
                document: document.to_owned(),
                angaben: mako_mabis::anforderung::AnforderungAngaben {
                    ausfuehrungsdatum: date,
                    zeitintervall: field("DTM", "273", 0)?,
                    version: field("RFF", "AUU", 0)?,
                    meldepunkt: field("LOC", "172", 1)?,
                    bilanzkreis: field("LOC", "237", 1)?,
                    bilanzierungsgebiet: field("LOC", "107", 1)?,
                    regelzone: field("LOC", "231", 1)?,
                    list_issuer_role: None,
                    profilgruppe: None,
                },
                pid,
                vorgang,
                sender: MarktpartnerCode::new(
                    o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    o.receiver()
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

// ── MaBiS Listenabgleich (UTILMD list + correction leg) ───────────────────────

/// Only the list head describes the issued series. Member references may describe corrected data.
fn list_context(u: &UtilmdMessage) -> Result<(&UtilmdTransaction, ListContext), EngineError> {
    fn one<T>(mut values: impl Iterator<Item = T>, field: &str) -> Result<T, EngineError> {
        let first = values.next().filter(|_| values.next().is_none());
        first.ok_or_else(|| {
            EngineError::Deserialization(format!("MaBiS list requires exactly one {field}"))
        })
    }
    let head = one(
        u.transactions()
            .iter()
            .filter(|t| t.ide.qualifier == edi_energy::utilmd_codes::IDE_LISTE),
        "IDE+Z01 head",
    )?;
    let date = one(
        u.dtm()
            .iter()
            .filter(|d| d.qualifier == edi_energy::utilmd_codes::dtm::AENDERUNG_ZUM),
        "DTM+157 balancing month",
    )?;
    let month = date
        .value_str()
        .filter(|m| {
            date.format.as_deref() == Some("610") && edifact::DtmValue::parse(m, "610").is_ok()
        })
        .ok_or_else(|| {
            EngineError::Deserialization(
                "MaBiS balancing month requires DTM+157 in 610 format".into(),
            )
        })?;
    let location = one(
        head.locations.iter().filter(|l| l.qualifier == "Z15"),
        "list-head LOC+Z15",
    )?
    .location_id
    .as_deref()
    .filter(|v| !v.is_empty())
    .ok_or_else(|| EngineError::Deserialization("empty MaBiS-Zählpunkt".into()))?;
    let sequence = one(
        head.sequences.iter().filter(|s| {
            s.seq.action.as_deref() == Some(edi_energy::utilmd_codes::SEQ_SUMMENZEITREIHE)
        }),
        "list-head SEQ+Z22",
    )?;
    let version = one(
        sequence
            .references
            .iter()
            .filter(|r| r.qualifier == edi_energy::utilmd_codes::RFF_ZEITREIHE),
        "list-head RFF+AUU",
    )?
    .reference
    .as_deref()
    .filter(|v| !v.is_empty())
    .ok_or_else(|| EngineError::Deserialization("empty MaBiS time series version".into()))?;
    Ok((
        head,
        ListContext {
            billing_period: BillingPeriod::new(format!("{}-{}", &month[..4], &month[4..])),
            mabis_zaehlpunkt: location.to_owned(),
            zeitreihen_version: version.to_owned(),
        },
    ))
}

/// Build an [`AdapterRegistry`] for [`MabisListenabgleichWorkflow`].
///
/// Extract the addressed list head and its `DTM+157` balancing period.
#[must_use]
pub fn mabis_listenabgleich_registry() -> AdapterRegistry<MabisListenabgleichWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Listenabgleich adapter".into(),
                )
            })?;

            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Listenabgleich adapter: expected UTILMD message".into(),
                ));
            };

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Listenabgleich adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            let (head, context) = list_context(u)?;
            let listennummer = head.vorgangsnummer().unwrap_or_default().to_owned();

            Ok(ListenabgleichCommand::ReceiveListe {
                original_order: None,
                pid,
                mabis_zaehlpunkt: context.mabis_zaehlpunkt,
                zeitreihen_version: context.zeitreihen_version,
                listennummer,
                sender: MarktpartnerCode::new(
                    u.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                ),
                receiver: MarktpartnerCode::new(
                    u.receiver()
                        .and_then(|n| n.party_id.as_deref())
                        .unwrap_or(""),
                ),
                billing_period: context.billing_period,
                message_ref: MessageRef::new(msg.message_ref()),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// The Listennummer a Korrekturliste / Prüfmitteilung answers: its head's
/// `SG6 RFF+TN` („Es ist die Listennummer aus der Lieferanten- bzw.
/// Bilanzierungsgebietsclearingliste zu verwenden", UTILMD AHB Strom 2.2
/// Kap. 13.2, Bedingung `[631]`, S. 843). The distributor's process runs
/// under it ([`mako_mabis::listenabgleich::liste_key`]).
#[must_use]
pub fn mabis_korrekturliste_referenz(msg: &AnyMessage) -> Option<String> {
    let AnyMessage::Utilmd(u) = msg else {
        return None;
    };
    let mut heads = u
        .transactions()
        .iter()
        .filter(|t| t.ide.qualifier == edi_energy::utilmd_codes::IDE_LISTE);
    let head = heads.next()?;
    if heads.next().is_some() {
        return None;
    }
    let mut refs = head
        .references
        .iter()
        .filter(|r| r.qualifier == edi_energy::utilmd_codes::rff::REFERENZ_VORGANGSNUMMER);
    let reference = refs.next()?.reference.as_ref().filter(|r| !r.is_empty())?;
    refs.next().is_none().then(|| reference.clone())
}

/// Map the list recipient’s correction or whole-list refusal to the issuing process.
///
/// The head's `STS+E01` and its `IDE+24` members are mutually exclusive
/// (Bedingungen `[238]` / `[630]`, UTILMD AHB Strom 2.2 Kap. 13.2, S. 842–843). The sent list determines the decision tree for the answer.
#[must_use]
pub fn mabis_listenabgleich_korrektur_registry() -> AdapterRegistry<MabisListenabgleichWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Korrekturliste adapter".into(),
                )
            })?;
            let AnyMessage::Utilmd(u) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Korrekturliste adapter: expected UTILMD message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Korrekturliste adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (kopf, context) = list_context(u)?;
            let transaktionen = u.transactions();
            let mitglieder: Vec<_> = transaktionen
                .iter()
                .filter(|t| t.ide.qualifier != edi_energy::utilmd_codes::IDE_LISTE)
                .collect();

            let mut codeliste = kopf.antwort().and_then(|a| a.codeliste.clone());
            let antwort = match kopf.antwort() {
                Some(kopfstatus) if mitglieder.is_empty() => {
                    if codeliste.is_none() {
                        return Err(EngineError::Deserialization(
                            "MaBiS whole-list status requires its decision tree (DE 1131)".into(),
                        ));
                    }
                    mako_mabis::listenabgleich::EingehendeAntwort::GesamtAblehnung {
                        antwortcode: kopfstatus.code.clone(),
                    }
                }
                Some(_) => {
                    return Err(EngineError::Deserialization(
                        "MaBiS Korrekturliste: a whole-list status excludes member positions"
                            .into(),
                    ));
                }
                None => {
                    let mut positionen = Vec::with_capacity(mitglieder.len());
                    for (i, t) in mitglieder.iter().enumerate() {
                        let malo = t
                            .marktlokation()
                            .or_else(|| t.tranche())
                            .ok_or_else(|| {
                                EngineError::Deserialization(format!(
                                    "MaBiS correction member {} has no Marktlokation or Tranche",
                                    i + 1
                                ))
                            })?
                            .to_owned();
                        let status = t.antwort().ok_or_else(|| {
                            EngineError::Deserialization(format!(
                                "MaBiS Korrekturliste adapter: IDE+24 #{} has no STS+E01",
                                i + 1
                            ))
                        })?;
                        let tree = status.codeliste.as_ref().ok_or_else(|| {
                            EngineError::Deserialization(format!(
                                "MaBiS correction member {} has no decision tree (DE 1131)",
                                i + 1
                            ))
                        })?;
                        if codeliste.as_ref().is_some_and(|c| c != tree) {
                            return Err(EngineError::Deserialization(format!(
                                "MaBiS Korrekturliste: IDE+24 #{} names a different decision tree",
                                i + 1
                            )));
                        }
                        codeliste.get_or_insert_with(|| tree.clone());
                        positionen.push((malo, status.code.clone()));
                    }
                    let member_segments = u
                        .segments()
                        .iter()
                        .skip_while(|s| {
                            s.tag != "IDE"
                                || s.element_str(0) != Some(edi_energy::utilmd_codes::IDE_VORGANG)
                        })
                        .take_while(|s| s.tag != "UNT")
                        .map(|s| mako_mabis::listenabgleich::ReceivedMemberSegment {
                            tag: s.tag.to_string(),
                            elements: s
                                .elements
                                .iter()
                                .map(|e| e.components().map(str::to_owned).collect())
                                .collect(),
                        })
                        .collect();
                    mako_mabis::listenabgleich::EingehendeAntwort::Korrekturliste {
                        positionen,
                        member_segments,
                    }
                }
            };

            Ok(ListenabgleichCommand::ReceiveKorrektur {
                pid,
                context,
                message_ref: MessageRef::new(msg.message_ref()),
                codeliste,
                antwort,
            })
        },
    ));
    registry
}

// ── MaBiS Summenzeitreihen (MSCONS 13003 / 13020 / 13023) ────────────────────

/// Build an [`AdapterRegistry`] carrying an inbound Summenzeitreihe version
/// into [`MabisBillingWorkflow`].
///
/// Three fields cannot come from the message alone and are resolved here:
///
/// - **Which Summenzeitreihe** — the 13003 / 13020 / 13023 columns carry no
///   `CCI` (MSCONS AHB 3.2 Kap. 8.3.3, S. 94–97). 13023 names the LF-AASZR by
///   its PID ([`mako_mabis::zeitreihe_aus_pid`]); every other version names its
///   series through the MaBiS-ZP in `SG6 LOC+172`, which was activated before
///   any version is sent (BK6-24-174 Anlage 3 Kap. 7.4.1, S. 83). The caller
///   reads that activation and passes it as `aktiviert`; without one the
///   version is refused by name rather than guessed across Tabelle 1.
/// - **The version** — the Erstellungszeitpunkt in `SG6 DTM+293`, which the
///   BIKO echoes back in IFTSTA `RFF+AUU`. It is the key both ends match on.
/// - **Whether the arrival is inside the Erstaufschlag window** — a calendar
///   fact about the Bilanzierungsmonat (Kap. 3.10 Tabelle 2), not something the
///   message states, and the thing that decides whether the BIKO will assign
///   „Abrechnungsdaten" or „Prüfdaten". It is judged on `received_at`, the
///   instant the door confirmed, as a Europe/Berlin date: the Fristen of
///   Tabelle 2 „beziehen sich auf den Zeitpunkt des Eingangs einer Meldung …
///   beim BIKO", so a version received on the last Erstaufschlag Werktag and
///   dispatched after midnight keeps its Erstaufschlag.
#[must_use]
pub fn mabis_summenzeitreihe_registry(
    received_at: time::OffsetDateTime,
    aktiviert: Option<mako_mabis::Zeitreihe>,
) -> AdapterRegistry<MabisBillingWorkflow> {
    let eingang = mako_fristen::berlin_date(received_at);
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Summenzeitreihe adapter".into(),
                )
            })?;
            let AnyMessage::Mscons(m) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Summenzeitreihe adapter: expected MSCONS message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Summenzeitreihe adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let segs = m.segments();
            let invalid = || {
                EngineError::Deserialization(
                    "MSCONS requires one addressed SG6 point, version and month".into(),
                )
            };
            let (loc_at, loc) = single_segment(segs, "LOC", None).ok_or_else(|| {
                EngineError::Deserialization(
                    "MSCONS requires one SG6 LOC+172 delivery point".into(),
                )
            })?;
            let (version_at, ver) = single_segment(segs, "DTM", Some("293")).ok_or_else(|| {
                EngineError::Deserialization("MSCONS requires one DTM+293 version".into())
            })?;
            let (month_at, period) = single_segment(segs, "DTM", Some("492")).ok_or_else(|| {
                EngineError::Deserialization("MSCONS requires one DTM+492 balancing month".into())
            })?;
            if loc.component_str(0, 0) != Some("172")
                || loc_at >= version_at
                || loc_at >= month_at
                || ver.component_str(0, 2) != Some("304")
                || period.component_str(0, 2) != Some("610")
                || segs[loc_at + 1..=version_at.max(month_at)]
                    .iter()
                    .any(|s| matches!(s.tag.as_ref(), "LIN" | "QTY" | "NAD" | "UNS"))
            {
                return Err(invalid());
            }
            let mabis_zp_raw = loc.component_str(1, 0).ok_or_else(invalid)?;
            let (sender, recipient) = message_parties(msg).ok_or_else(invalid)?;

            let zeitreihe = mako_mabis::zeitreihe_aus_pid(pid.as_u32())
                .or(aktiviert)
                .ok_or_else(|| {
                    EngineError::Deserialization(format!(
                        "MaBiS Summenzeitreihe adapter: MaBiS-ZP '{}' has no recorded \
                         Aktivierung (55062) naming its Summenzeitreihe, and MSCONS {pid} \
                         does not name one — a version is sent only for an activated \
                         MaBiS-ZP (BK6-24-174 Anlage 3 Kap. 7.4.1)",
                        mabis_zp_raw
                    ))
                })?;

            let mabis_zp = mako_mabis::MabisZaehlpunktId::new(mabis_zp_raw).map_err(|e| {
                EngineError::Deserialization(format!(
                    "MaBiS Summenzeitreihe adapter: SG6 LOC+172 Meldepunkt: {e}"
                ))
            })?;

            // SG6 DTM+293 — the Erstellungszeitpunkt that *is* the version.
            let stamp = ver
                .component_str(0, 1)
                .filter(|s| valid_utc_version(s))
                .ok_or_else(invalid)?;
            let version = mako_mabis::SzrVersion::new(stamp)
                .map_err(|e| EngineError::Deserialization(e.to_string()))?;
            let monat_raw = period
                .component_str(0, 1)
                .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(invalid)?;
            let bilanzierungsmonat = billing_period_head(monat_raw);

            // Which phase the arrival falls in — the calendar decides, not the
            // message (Kap. 3.10 Tabelle 2), on the day of receipt.
            let monat = Some(bilanzierungsmonat_aus(monat_raw).ok_or_else(|| {
                EngineError::Deserialization(format!(
                    "MaBiS Summenzeitreihe adapter: DTM+492 '{monat_raw}' is no `CCYYMM` \
                     Bilanzierungsmonat"
                ))
            })?);
            let im_erstaufschlag =
                monat.is_some_and(|monat| monat.phase(zeitreihe, eingang).ist_erstaufschlag());
            let clearing_ende = monat.and_then(|monat| {
                monat.clearing_ende(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Bka)
            });
            let kbka_clearing_ende = monat.and_then(|monat| {
                monat.clearing_ende(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Kbka)
            });

            Ok(BillingCommand::ReceiveSummenzeitreihe {
                pid,
                zeitreihe,
                mabis_zp,
                bilanzierungsmonat,
                version,
                im_erstaufschlag,
                clearing_ende,
                kbka_clearing_ende,
                absender: MarktpartnerCode::new(sender),
                biko_id: mako_engine::types::BikoId::new(recipient),
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

/// The Fristenkalender of the Bilanzierungsmonat a `CCYYMM` value names.
fn bilanzierungsmonat_aus(document_date: &str) -> Option<mako_mabis::Bilanzierungsmonat> {
    let year: i32 = document_date.get(..4)?.parse().ok()?;
    let month: u8 = document_date.get(4..6)?.parse().ok()?;
    let month = time::Month::try_from(month).ok()?;
    let letzter = time::util::days_in_month(month, year);
    time::Date::from_calendar_date(year, month, letzter)
        .ok()
        .map(mako_mabis::Bilanzierungsmonat::new)
}

// ── MaBiS Anforderung Ablehnung (ORDRSP 19204) ───────────────────────────────

/// Build an [`AdapterRegistry`] for the one Ablehnung a MaBiS Anforderung has.
///
/// ORDRSP 19204 „Ablehnung Ab-/Bestellung der Aggregationsebene" (ÜNB → BKV)
/// answers **17207 only**. The ÜNB reads it out of `E_0003` for a Bestellung and
/// `E_0022` for an Abbestellung, so the EBD travels with the code and the
/// workflow checks the pair — a code read against the wrong tree means something
/// else there.
#[must_use]
pub fn mabis_anforderung_ablehnung_registry() -> AdapterRegistry<MabisAnforderungWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Ablehnung adapter".into(),
                )
            })?;
            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Ablehnung adapter: expected ORDRSP message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Ablehnung adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            // `SG2 AJT+<code>+<EBD>` — the Antwortcode (DE 4465) and the tree it
            // belongs to (DE 1082), Muss on the 19204 (ORDRSP AHB, Nr 00015).
            // The ORDRSP MIG defines no `STS` segment at all.
            let ajt = o
                .ajt()
                .filter(|_| o.segments().iter().filter(|s| s.tag == "AJT").count() == 1)
                .ok_or_else(|| {
                    EngineError::Deserialization(
                        "MaBiS Ablehnung adapter: no SG2 AJT — the Ablehnung carries no \
                     Antwortcode"
                            .into(),
                    )
                })?;
            let code = ajt.antwortcode.clone();
            let ebd = ajt.ebd.clone().unwrap_or_default();

            let (respondent, requester) = super::message_parties(msg).ok_or_else(|| {
                EngineError::Deserialization("19204 requires both addressed parties".into())
            })?;
            let document = crate::orchestrator::market_reference::header_order_reference(msg, "ON")
                .ok_or_else(|| {
                    EngineError::Deserialization(
                        "19204 requires the original ORDERS document in SG1 RFF+ON".into(),
                    )
                })?;
            Ok(AnforderungCommand::ReceiveAblehnung {
                original: mako_mabis::anforderung::OrderAddress {
                    requester: MarktpartnerCode::new(requester),
                    respondent: MarktpartnerCode::new(respondent),
                    document: document.into(),
                },
                pid,
                ebd,
                code,
                message_ref: MessageRef::new(msg.message_ref()),
            })
        },
    ));
    registry
}

// ── MaBiS normierte Profile (MSCONS 13010–13012, ORDERS 17211) ───────────────

/// Build an [`AdapterRegistry`] for [`MabisProfilWorkflow`].
///
/// Converts an inbound MSCONS profile delivery into
/// [`ProfilCommand::ReceiveProfile`]. The NB's copy of a Reklamation (ORDERS
/// 17211) goes through [`mabis_profil_reklamation_registry`].
/// Build an [`AdapterRegistry`] for the NB's side of the Profil-Reklamation:
/// the LF's ORDERS 17211 (ORDERS AHB 1.1b Kap. 5.5, S. 126–127) becomes
/// `ReceiveReklamation` — `FTX+AFH` DE 4441 the `E_0100` code and `SG1
/// RFF+ACW` the reclaimed MSCONS' `BGM` DE 1004.
#[must_use]
pub fn mabis_profil_reklamation_registry() -> AdapterRegistry<MabisProfilWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for MaBiS Profil-Reklamation adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Profil-Reklamation adapter: expected ORDERS 17211".into(),
                ));
            };
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let invalid=|| EngineError::Deserialization("17211 requires its addressed original MSCONS in SG1 RFF+ACW and the E_0100 decision".into());
            let (lf,nb)=message_parties(msg).ok_or_else(invalid)?;
            let document=document_number(msg).ok_or_else(invalid)?;
            let af=single_segment(o.segments(),"FTX",Some("AFH")).ok_or_else(invalid)?.1;
            let antwortcode=af.component_str(2,0).ok_or_else(invalid)?.to_owned();
            let reklamierte_nachricht=crate::orchestrator::market_reference::header_order_reference(msg,"ACW").ok_or_else(invalid)?.to_owned();
            Ok(ProfilCommand::ReceiveReklamation {
                reklamation: mako_mabis::ReklamationEingang {
                    lf:MarktpartnerCode::new(lf),nb:MarktpartnerCode::new(nb),dokumentennummer:document.into(),
                    reklamierte_nachricht,
                    antwortcode,
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

#[must_use]
pub fn mabis_profil_registry() -> AdapterRegistry<MabisProfilWorkflow> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for MaBiS Profil adapter".into())
            })?;
            let AnyMessage::Mscons(m) = msg else {
                return Err(EngineError::Deserialization(
                    "MaBiS Profil adapter: expected MSCONS message".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "MaBiS Profil adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;

            let (validation_passed, validation_errors) = super::ahb_verdict(msg);

            // MSCONS AHB 3.2 ch. 8.1.4: SG6 DTM+157 dates a Profilschar;
            // DTM+293 supplies its version independently of the document date.
            let (sender, recipient) = message_parties(msg).ok_or_else(|| {
                EngineError::Deserialization(
                    "the profile must have one sender and recipient".into(),
                )
            })?;
            let document = super::document_number(msg).ok_or_else(|| {
                EngineError::Deserialization("the profile must have one BGM document".into())
            })?;
            let measures = m
                .segments()
                .iter()
                .take_while(|s| s.tag.as_ref() != "LIN")
                .collect::<Vec<_>>();
            let value = |qualifier: &str, fmt: &str| {
                let mut dtms = measures.iter().filter(|s| {
                    s.tag.as_ref() == "DTM" && s.component_str(0, 0) == Some(qualifier)
                });
                let first = dtms.next()?;
                (dtms.next().is_none() && first.component_str(0, 2) == Some(fmt))
                    .then(|| first.component_str(0, 1))
                    .flatten()
            };
            let valid_from_month = value("157", "610")
                .filter(|v| bilanzierungsmonat_aus(v).is_some())
                .map(BillingPeriod::new);
            let version = value("293", "304")
                .filter(|v| valid_utc_version(v))
                .map(SzrVersion::new)
                .transpose()
                .map_err(|e| EngineError::Deserialization(e.to_string()))?;
            Ok(ProfilCommand::ReceiveProfile {
                pid,
                sender: MarktpartnerCode::new(sender),
                receiver: MarktpartnerCode::new(recipient),
                valid_from_month,
                version,
                message_ref: MessageRef::new(msg.message_ref()),
                dokumentennummer: document.into(),
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

// ── MaBiS-ZP series resolution ───────────────────────────────────────────────

/// Whether a lifecycle Anfrage or Weiterleitung PID activates or deactivates.
///
/// Unlike the series, this **is** derivable from the PID: every Anfrage and
/// Weiterleitung code in [`ZP_FAMILIEN`] belongs to exactly one direction.
fn zp_vorgang_for_pid(pid: u32) -> Option<ZpVorgang> {
    ZP_FAMILIEN
        .iter()
        .find(|f| f.anfrage == pid || f.weiterleitung == Some(pid))
        .map(|f| f.vorgang)
}

/// Resolve which Summenzeitreihe a MaBiS-ZP lifecycle UTILMD is about.
///
/// For the codes that carry their own series (55071/55072 Zuordnungsermächtigung,
/// 55197–55200 · 55203–55214 AAÜZ/LF-AASZR) the PID is unambiguous and the `SG10` pair is not
/// needed. For the **generic** 55062/55063 it is the only discriminator there
/// is, and a missing or unknown one is refused rather than defaulted: eleven
/// series share the code and five of them owe no answer, so a wrong guess either
/// invents an obligation or drops one.
fn zp_serie_from_utilmd(
    msg: &AnyMessage,
    pid: u32,
    aktiviert: Option<ZpSerie>,
) -> Result<ZpSerie, EngineError> {
    // A PID used by exactly one series needs no lookup.
    // A pure Prozessschritt-4 code (55205/55208/55211/55214) names its
    // series as plainly as an Anfrage code does.
    let mut kandidaten: Vec<ZpSerie> = ZP_FAMILIEN
        .iter()
        .filter(|f| f.anfrage == pid || f.weiterleitung == Some(pid))
        .map(|f| f.serie)
        .collect();
    kandidaten.dedup();
    if let [einzige] = kandidaten[..] {
        return Ok(einzige);
    }

    let AnyMessage::Utilmd(u) = msg else {
        return Err(EngineError::Deserialization(
            "MaBiS-ZP lifecycle adapter: expected UTILMD message".into(),
        ));
    };

    let Some(cav) = utilmd_cav(u, CCI_BEZEICHNUNG_SUMMENZEITREIHE) else {
        // The Deaktivierung names no series; its activation does.
        return aktiviert
            .filter(|serie| kandidaten.contains(serie))
            .ok_or_else(|| {
                EngineError::Deserialization(format!(
                    "MaBiS-ZP lifecycle adapter: PID {pid} is shared by {} Summenzeitreihen; \
                     it carries no SG10 CCI+++{CCI_BEZEICHNUNG_SUMMENZEITREIHE} and the \
                     MaBiS-ZP has no recorded Aktivierung naming its series",
                    kandidaten.len()
                ))
            });
    };
    let verantwortlicher =
        utilmd_merkmal_of_class(u, CCI_KLASSENTYP_VERANTWORTLICHER).ok_or_else(|| {
            EngineError::Deserialization(
                "MaBiS-ZP lifecycle adapter: SG10 CCI+6 (Verantwortlicher) is missing".into(),
            )
        })?;

    ZpSerie::from_wire(&cav, &verantwortlicher).ok_or_else(|| {
        EngineError::Deserialization(format!(
            "MaBiS-ZP lifecycle adapter: CAV '{cav}' / Verantwortlicher '{verantwortlicher}' \
             names no MaBiS Summenzeitreihe"
        ))
    })
}

/// The `CAV` DE 7111 code under the `SG10` characteristic whose DE 7037 Merkmal
/// is `merkmal` and whose DE 7059 Klassentyp is unused.
///
/// Both halves of the key matter: `SG10` repeats, one group per Merkmal, so
/// reading the first `CAV` in the message would take a value out of whichever
/// characteristic happened to come first.
fn utilmd_cav(u: &edi_energy::messages::utilmd::UtilmdMessage, merkmal: &str) -> Option<String> {
    super::cav_codes_under_merkmal(u.segments(), merkmal)
        .next()
        .map(str::to_owned)
}

/// The DE 7037 Merkmal of the `SG10` characteristic whose DE 7059 Klassentyp is
/// `klassentyp`.
fn utilmd_merkmal_of_class(
    u: &edi_energy::messages::utilmd::UtilmdMessage,
    klassentyp: &str,
) -> Option<String> {
    super::cci_merkmal_of_class(u.segments(), klassentyp).map(str::to_owned)
}

/// ZG-T11 identifies one status recipient's series version (IFTSTA AHB 2.1 ch. 5.2–5.3 pp. 9–13).
pub(crate) struct SeriesStatus<'a> {
    pub point: &'a str,
    pub month: &'a str,
    pub version: SzrVersion,
    pub tree: &'a str,
    pub code: &'a str,
    category: &'a str,
    result: &'a str,
    pub evidence: mako_mabis::bilanzkreisabrechnung::StatusEvidence,
}

impl SeriesStatus<'_> {
    pub(crate) fn assessment(
        &self,
        pid: Pruefidentifikator,
    ) -> mako_mabis::bilanzkreisabrechnung::SeriesAssessment {
        mako_mabis::bilanzkreisabrechnung::SeriesAssessment {
            pid,
            version: self.version.clone(),
            at: self.evidence.at.clone(),
            status: mako_mabis::bilanzkreisabrechnung::AdditionalStatus {
                category: self.category.into(),
                result: self.result.into(),
                code: self.code.into(),
                tree: self.tree.into(),
            },
        }
    }
}

fn single_segment<'a>(
    segments: &'a [OwnedSegment],
    tag: &str,
    qualifier: Option<&str>,
) -> Option<(usize, &'a OwnedSegment)> {
    let mut matching = segments.iter().enumerate().filter(|(_, s)| {
        s.tag == tag && qualifier.is_none_or(|q| s.component_str(0, 0) == Some(q))
    });
    let item = matching.next()?;
    matching.next().is_none().then_some(item)
}

pub(crate) fn series_status(msg: &AnyMessage, pid: u32) -> Option<SeriesStatus<'_>> {
    let AnyMessage::Iftsta(m) = msg else {
        return None;
    };
    let segments = m.segments();
    let (eqd_at, eqd) = single_segment(segments, "EQD", None)?;
    let (pid_at, _) = single_segment(segments, "RFF", Some("Z13"))?;
    let (auu_at, auu) = single_segment(segments, "RFF", Some("AUU"))?;
    let (loc_at, loc) = single_segment(segments, "LOC", None)?;
    let (month_at, period) = single_segment(segments, "DTM", Some("492"))?;
    let (time_at, assigned) = single_segment(segments, "DTM", Some("334"))?;
    let (doc_at, document) = single_segment(segments, "DTM", Some("137"))?;
    let (status_at, status) = match pid {
        21_000 | 21_001 | 21_005 => single_segment(segments, "STS", None)?,
        21_002 => single_segment(segments, "STS", Some("Z02"))?,
        21_003 | 21_004 => single_segment(segments, "STS", Some("Z04"))?,
        _ => return None,
    };
    let point = loc.component_str(1, 0)?;
    let month = period.component_str(0, 1)?;
    let at = assigned.component_str(0, 1)?;
    let issued = document.component_str(0, 1)?.strip_suffix("+00")?;
    let issued = format!("{issued}00+00");
    if eqd.component_str(0, 0) != Some("Z01")
        || eqd.component_str(1, 0) != Some("1")
        || !(doc_at < eqd_at
            && eqd_at < pid_at
            && pid_at < auu_at
            && auu_at < loc_at
            && loc_at < month_at
            && month_at < time_at
            && time_at < status_at)
        || loc.component_str(0, 0) != Some("172")
        || mako_mabis::MabisZaehlpunktId::new(point).is_err()
        || month.len() != 6
        || !month.bytes().all(|b| b.is_ascii_digit())
        || bilanzierungsmonat_aus(month).is_none()
        || period.component_str(0, 2) != Some("610")
        || assigned.component_str(0, 2) != Some("304")
        || document.component_str(0, 2) != Some("303")
        || !valid_utc_version(at)
        || !valid_utc_version(&issued)
        || at > issued.as_str()
    {
        return None;
    }
    let element = if matches!(pid, 21_003 | 21_004) { 1 } else { 2 };
    let tree = status.component_str(element, 1)?;
    let code = status.component_str(element, 0)?;
    let version = auu.component_str(0, 1)?;
    if !valid_utc_version(version) || version > at {
        return None;
    }
    let mut supplementary = Vec::new();
    for (pos, s) in segments.iter().enumerate().filter(|(_, s)| s.tag == "STS") {
        if pos == status_at {
            continue;
        }
        let category = s.component_str(0, 0)?;
        if pos <= time_at
            || !matches!((pid, category), (21_003 | 21_004, "Z03") | (21_004, "Z13"))
            || supplementary.iter().any(
                |e: &mako_mabis::bilanzkreisabrechnung::AdditionalStatus| e.category == category,
            )
        {
            return None;
        }
        supplementary.push(mako_mabis::bilanzkreisabrechnung::AdditionalStatus {
            category: category.to_owned(),
            result: s.component_str(1, 0).unwrap_or_default().into(),
            code: s.component_str(2, 0)?.into(),
            tree: s.component_str(2, 1)?.into(),
        });
    }
    Some(SeriesStatus {
        point,
        month,
        version: SzrVersion::new(version).ok()?,
        tree,
        code,
        category: status.component_str(0, 0)?,
        result: status.component_str(1, 0).unwrap_or_default(),
        evidence: mako_mabis::bilanzkreisabrechnung::StatusEvidence {
            at: at.into(),
            tree: tree.into(),
            supplementary,
        },
    })
}

fn valid_utc_version(s: &str) -> bool {
    let Some(stamp) = s.strip_suffix("+00") else {
        return false;
    };
    time::PrimitiveDateTime::parse(
        stamp,
        time::macros::format_description!("[year][month][day][hour][minute][second]"),
    )
    .is_ok()
}

fn build_mabis_iftsta_command(msg: &AnyMessage) -> Result<BillingCommand, EngineError> {
    let pid = msg
        .detect_pruefidentifikator()
        .map_err(|e| EngineError::Deserialization(e.to_string()))
        .and_then(convert_pid)?;
    let raw = pid.as_u32();
    if !IFTSTA_DATENSTATUS_PIDS.contains(&raw) && raw != IFTSTA_ABWEISUNG_PID {
        return Err(EngineError::Deserialization(format!(
            "IFTSTA {pid} is not a BIKO reply"
        )));
    }
    let status = series_status(msg, raw).ok_or_else(|| {
        EngineError::Deserialization(format!(
            "IFTSTA {pid} needs one addressed ZG-T11, status time and decision"
        ))
    })?;
    Ok(BillingCommand::ReceiveIftsta {
        pid,
        version: status.version,
        evidence: Some(status.evidence),
        datenstatus: Datenstatus::from_code(status.code).filter(|_| raw != IFTSTA_ABWEISUNG_PID),
        abweisungsgrund: (raw == IFTSTA_ABWEISUNG_PID)
            .then(|| format!("{}/{}", status.tree, status.code)),
        message_ref: MessageRef::new(msg.message_ref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 13003 version of the Bilanzkreissummenzeitreihe for September 2026,
    /// made on `nachrichtendatum` (`CCYYMMDD`).
    fn summenzeitreihe_vom(nachrichtendatum: &str, monat: Option<&str>) -> AnyMessage {
        let monat = monat.map_or_else(String::new, |m| format!("DTM+492:{m}:610'"));
        let raw = format!(
            "UNA:+.? 'UNB+UNOC:3+9900357000004:500+9900357000011:500+261016:2130+1'\
             UNH+1+MSCONS:D:04B:UN:2.4c'BGM+BK+DOK13003+9'\
             DTM+137:{nachrichtendatum}1200?+00:303'RFF+Z13:13003'\
             NAD+MS+9900357000004::293'NAD+MR+9900357000011::293'UNS+D'NAD+DP'\
             LOC+172+DE0004030099000000000000000012345'{monat}\
             DTM+293:20261016213000?+00:304'\
             LIN+1'QTY+220:100'UNT+17+1'UNZ+1+1'"
        );
        edi_energy::parse(raw.as_bytes()).expect("the Summenzeitreihe parses")
    }

    /// The series the MaBiS-ZP was activated for — the BK-SZR (Kategorie A).
    fn bk_szr_a() -> mako_mabis::Zeitreihe {
        mako_mabis::ZpSerie::BilanzkreissummenzeitreiheNb
            .zeitreihe()
            .expect("a Tabelle-1 row")
    }

    fn summenzeitreihe() -> AnyMessage {
        summenzeitreihe_vom("20260930", Some("202609"))
    }

    fn dispatch(msg: &AnyMessage, received_at: time::OffsetDateTime) -> BillingCommand {
        let fv = FormatVersion::parse("FV2026-04-01").expect("known");
        let raw: &dyn Any = msg;
        mabis_summenzeitreihe_registry(received_at, Some(bk_szr_a()))
            .dispatch(raw, &fv)
            .expect("dispatched")
    }

    fn im_erstaufschlag(received_at: time::OffsetDateTime) -> bool {
        match dispatch(&summenzeitreihe(), received_at) {
            BillingCommand::ReceiveSummenzeitreihe {
                im_erstaufschlag, ..
            } => im_erstaufschlag,
            _ => panic!("the adapter builds ReceiveSummenzeitreihe"),
        }
    }

    /// A version is placed in the Bilanzierungsmonat of its `SG6 DTM+492`,
    /// not of its Nachrichtendatum: a September version made on 02.10. is
    /// judged against September's windows.
    /// The value is a counterparty's: a multi-byte character across a cut is an
    /// unusable month, never a panic of the ingest task.
    #[test]
    fn a_month_with_a_multibyte_character_is_unusable() {
        assert!(bilanzierungsmonat_aus("202610").is_some());
        for raw in ["202\u{20ac}", "2026\u{20ac}", "20261\u{e4}", "2026", ""] {
            assert!(bilanzierungsmonat_aus(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn a_september_version_sent_in_october_is_judged_against_september() {
        let (zeitreihe, _) = mako_mabis::zeitreihe_aus_cav("Z97").expect("Z97");
        let september = mako_mabis::Bilanzierungsmonat::new(time::macros::date!(2026 - 09 - 30));
        let erwartet = september
            .clearing_ende(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Bka)
            .expect("the BK-SZR has a BKA close");
        let erst = september
            .erstaufschlag(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Bka)
            .expect("the BK-SZR has an Erstaufschlag")
            .von;
        let received = mako_fristen::berlin_at(erst, time::macros::time!(10:00));
        match dispatch(&summenzeitreihe_vom("20261002", Some("202609")), received) {
            BillingCommand::ReceiveSummenzeitreihe {
                bilanzierungsmonat,
                clearing_ende,
                im_erstaufschlag,
                ..
            } => {
                assert_eq!(bilanzierungsmonat.as_str(), "202609");
                assert_eq!(clearing_ende, Some(erwartet));
                assert!(
                    im_erstaufschlag,
                    "received inside September's Erstaufschlag"
                );
            }
            _ => panic!("the adapter builds ReceiveSummenzeitreihe"),
        }
    }

    /// A version without its Bilanzierungsmonat is refused rather than placed
    /// by its Nachrichtendatum.
    #[test]
    fn a_version_without_its_bilanzierungsmonat_is_refused() {
        let fv = FormatVersion::parse("FV2026-04-01").expect("known");
        let msg = summenzeitreihe_vom("20261002", None);
        let raw: &dyn Any = &msg;
        let Err(refused) =
            mabis_summenzeitreihe_registry(time::OffsetDateTime::UNIX_EPOCH, Some(bk_szr_a()))
                .dispatch(raw, &fv)
        else {
            panic!("a version without DTM+492 is refused");
        };
        assert!(refused.to_string().contains("DTM+492"), "{refused}");
    }

    /// The Erstaufschlag is judged on the day the version arrived, in
    /// gesetzlicher deutscher Zeit — „Zeitpunkt des Eingangs einer Meldung …
    /// beim BIKO" (MaBiS Kap. 3.10, S. 21) — never on the day it is dispatched,
    /// and never on its UTC date.
    #[test]
    fn the_erstaufschlag_is_judged_on_the_receipt_day() {
        let (zeitreihe, _) = mako_mabis::zeitreihe_aus_cav("Z97").expect("Z97");
        let letzter = mako_mabis::Bilanzierungsmonat::new(time::macros::date!(2026 - 09 - 30))
            .erstaufschlag(zeitreihe, mako_mabis::fristen::Abrechnungslauf::Bka)
            .expect("the BK-SZR has an Erstaufschlag")
            .bis;
        let berlin = |date: time::Date, h: u8, m: u8| {
            mako_fristen::berlin_at(date, time::Time::from_hms(h, m, 0).expect("valid"))
        };
        assert!(
            im_erstaufschlag(berlin(letzter, 23, 30)),
            "received 23:30 MESZ on the last Erstaufschlag day {letzter}"
        );
        let danach = letzter.next_day().expect("a next day");
        let spaeter = berlin(danach, 0, 30);
        assert_eq!(spaeter.to_offset(time::UtcOffset::UTC).date(), letzter);
        assert!(
            !im_erstaufschlag(spaeter),
            "00:30 MESZ the next day is past it, although its UTC date is not"
        );
    }
}
