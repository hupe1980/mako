//! Every Prüfidentifikator mako sends renders to a message its own
//! Prüfschablone accepts — the check the pre-send gate
//! (`transport::as4_sender`) runs before any delivery.
//!
//! The denominator is the published inventory, not a list kept here:
//! [`every_published_pid_has_a_case_or_is_named`] reads every PID of the
//! Anwendungsübersicht der Prüfidentifikatoren
//! (`edi_energy::kommunikation::veroeffentlichte_pids`) and holds it against
//! the cases of this module. A PID without one stands in [`NICHT_GESENDET`]
//! when no door and no workflow emits it, with what it is, and otherwise in
//! [`OHNE_FALL`], which may only shrink: a case added without striking its PID
//! fails, and so does a PID the next edition publishes.
//!
//! An answer goes out in the release of the process it answers, which keeps
//! the format version it started under until it completes (AGENTS.md
//! *Format-version coexistence*). So each case is swept once per process
//! start in [`STARTS`] — one before the 01.10.2026 cutover, one after — and
//! validated against that process's own release, not the one in force today.
//!
//! Each case drives its workflow as production does — the inbound Anfrage, then
//! the answer command — and hands the outbox entry the answer writes to the
//! renderer, the parser and the AHB validation, so a renderer or workflow
//! change that drops a Muss place fails here rather than dead-lettering the
//! message in production.
//!
//! The Bestätigungen EoG 44014 and 55014 carry the Marktlokation's record
//! from marktd; their cases run the combined deployments of
//! `e2e_gnb_lf_combined_gas` and `e2e_nb_lf_combined_strom`, whose loopbacks
//! gate every UTILMD.

use mako_engine::outbox::PendingOutbox;
use mako_engine::types::{MaLo, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
use mako_engine::version::FormatVersion;
use mako_engine::workflow::Workflow;
use mako_gpke::{
    AnkuendigungZuordnungLfCommand, GpkeAnkuendigungZuordnungLfWorkflow, GpkeNeuanlageWorkflow,
    LfAntwort, LfVorgangsdaten, NeuanlageCommand,
};

const NB: &str = "9900357000004";
const LF: &str = "9900000000001";
/// The new supplier whose Kündigung the LFA answers.
const LFN: &str = "9900000000002";
const MALO: &str = "51238696012";
const MELO: &str = "DE0000000000000000000000000000042";

/// `11XBK-STD------Y`, the Strom Bilanzkreis EIC the profile skeleton samples.
const BILANZKREIS: &str = "11XBK-STD------Y";

/// Builds the outbox entry one answer writes.
type Antwort = fn() -> PendingOutbox;

/// The answers that pass their profile, by Prüfidentifikator.
const SWEEP: &[(u32, Antwort)] = &[
    (55052, bestaetigung_ende_msb),
    (55602, || {
        neuanlage(
            55600,
            LfAntwort::zustimmung("A09", "E_0608").with_messlokation(MELO, msb()),
        )
    }),
    (55602, || {
        neuanlage(
            55600,
            LfAntwort::zustimmung("A09", "E_0608").with_klassifizierung("ZW6"),
        )
    }),
    (55603, || {
        neuanlage(
            55601,
            LfAntwort::zustimmung("A18", "E_0608").with_messlokation(MELO, msb()),
        )
    }),
    (55604, || neuanlage(55600, ablehnung("E_0608"))),
    (55605, || neuanlage(55601, ablehnung("E_0608"))),
    (55608, || {
        zuordnung_lf(LfAntwort::zustimmung("A01", "E_0603").with_bilanzkreis(BILANZKREIS))
    }),
    (55609, || zuordnung_lf(ablehnung("E_0603"))),
    // `DTM+93` answers a Kündigung to a fixed date, `DTM+471` one „zum
    // nächstmöglichen Termin" (Kap. 8.1, Bedingungen `[704]`, `[18]`).
    // A verbrauchende Marktlokation's 55017 states the Vorjahresverbrauch
    // (`[480]`, S. 63).
    (55017, || {
        kuendigung(
            false,
            LfAntwort::zustimmung("A09", "E_0614").with_vorjahresverbrauch(3_250),
        )
    }),
    (55017, || {
        kuendigung(
            true,
            LfAntwort::zustimmung("A17", "E_0614")
                .with_termin("20270331")
                .with_vorjahresverbrauch(3_250),
        )
    }),
    (55018, || {
        kuendigung(
            false,
            LfAntwort::ablehnung("A08", "E_0614").with_bemerkung("Vollmacht unleserlich"),
        )
    }),
    // `FTX+ACB` beside `A99` alone (Kap. 8.6, Bedingung `[48]`).
    (55015, eog_ablehnung_sonstiges),
];

/// The days the swept processes start on: under fv20251001 and under
/// fv20261001, the two UTILMD Strom releases in force at once.
const STARTS: [time::Date; 2] = [
    time::macros::date!(2026 - 09 - 15),
    time::macros::date!(2026 - 10 - 15),
];

/// The format version a process started on `day` runs under — the newest in
/// force that day, which is what makod stamps on its `WorkflowId`.
fn started_on(day: time::Date) -> FormatVersion {
    edi_energy::registry::ReleaseRegistry::global()
        .format_versions_in_force_on(day)
        .into_iter()
        .filter_map(|s| FormatVersion::parse(&s).ok())
        .max()
        .expect("a format version in force")
}

#[test]
fn every_swept_answer_passes_its_profile() {
    let mut failures = Vec::new();
    for start in STARTS {
        let fv = started_on(start);
        for (expected, build) in SWEEP {
            let pending = build();
            assert_eq!(pending.payload["pid"], *expected, "{:#}", pending.payload);
            let (_, found) = findings(&pending, &fv);
            if !found.is_empty() {
                failures.push(format!("{expected} under {fv}:\n  {}", found.join("\n  ")));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "answers short of their profile:\n{}",
        failures.join("\n")
    );
}

// DVGW-Codenummern: NAD DE 3055 `332`, the code a Gas MIG admits.
const GNB_GAS: &str = "9807317000007";
const LFA_GAS: &str = "9870012345678";

/// The GNB (or LFN) and the LFA of the Gas cases, under DVGW-Codenummern, as
/// the LFA's deployment sees them.
fn gas_parties() -> makod::party_registry::MpIdRegistry {
    gas_parties_as(LFA_GAS)
}

/// [`gas_parties`] for the deployment of `own`, which sends.
fn gas_parties_as(own: &str) -> makod::party_registry::MpIdRegistry {
    use makod::config::PartyConfig;
    let party = |mp_id: &str, role: &str| PartyConfig {
        mp_id: mp_id.to_owned(),
        roles: vec![role.to_owned()],
        primary: mp_id == own,
        agency: None,
        as4: None,
    };
    makod::party_registry::MpIdRegistry::from_config(&[party(LFA_GAS, "LF"), party(GNB_GAS, "NB")])
        .expect("registry")
}

/// A refused Kündigung states what its AHB column asks for beside each code:
/// the end already confirmed, the date the contract can still be terminated to
/// and the Kündigungsfrist (UTILMD AHB Strom 2.2 Kap. 8.1, S. 59–61; Gas 1.2
/// Kap. 5.3, S. 30–32). Without one of them no message leaves.
#[test]
fn every_ablehnung_kuendigung_states_the_contract_facts_of_its_code() {
    use mako_engine::lf_vorgang::{BestaetigtGegenueber, Kuendigungsangaben};
    use mako_pruefung::codes::{Cluster, EBD_KUENDIGUNG, EBD_KUENDIGUNG_GAS, codes_im_cluster};

    let (strom, gas) = (registry(), gas_parties());
    let mut failures = Vec::new();
    for (ebd, anfrage, expected) in [
        (EBD_KUENDIGUNG, 55_016, 55_018),
        (EBD_KUENDIGUNG_GAS, 44_016, 44_018),
    ] {
        for (code, gegenueber, frist) in codes_im_cluster(ebd, Cluster::Ablehnung).flat_map(|c| {
            [
                (c, BestaetigtGegenueber::Kunde, "01MR"),
                (c, BestaetigtGegenueber::Lieferant, "03MT"),
                (c, BestaetigtGegenueber::Kunde, "03MQ"),
            ]
        }) {
            let known = Kuendigungsangaben {
                bestaetigtes_ende: Some(time::macros::date!(2027 - 03 - 01)),
                bestaetigt_gegenueber: Some(gegenueber),
                abweichender_termin: Some(time::macros::date!(2027 - 07 - 01)),
                kuendigungsfrist: Some(frist.to_owned().try_into().unwrap()),
            };
            let bemerkung = code
                .braucht_bemerkung
                .then(|| "Vollmacht unleserlich".to_owned());
            let answer = |angaben: Kuendigungsangaben| {
                kuendigung_ablehnen(anfrage, code.code, bemerkung.clone(), angaben)
            };
            let angaben = known.clone().fuer(anfrage, code.code);
            let pflicht = Kuendigungsangaben::pflicht(anfrage, code.code);
            if !pflicht.is_empty() {
                answer(Kuendigungsangaben::default()).expect_err(code.code);
            }
            if angaben != known {
                answer(known.clone()).expect_err(code.code);
            }
            let pending = answer(angaben.clone()).unwrap_or_else(|e| panic!("{}: {e}", code.code));
            assert_eq!(pending.payload["pid"], expected);
            for start in STARTS {
                let fv = started_on(start);
                let parties = if anfrage == 44_016 { &gas } else { &strom };
                let (_, mut found) = findings_with(&pending, &fv, parties);
                let mut om = crate::support::outbox_message(
                    &pending.message_type,
                    &pending.recipient,
                    pending.payload.clone(),
                );
                om.format_version = Some(fv.clone());
                let wire = makod::edifact_renderer::render_to_wire_bytes(&om, parties).unwrap();
                let wire = String::from_utf8_lossy(&wire.bytes);
                let day = if anfrage == 44_016 { "0400" } else { "2200" };
                let (ende, zum) = if anfrage == 44_016 {
                    ("202703010500", "20270701")
                } else {
                    ("202702282300", "20270630")
                };
                let qualifier = match gegenueber {
                    BestaetigtGegenueber::Kunde => "Z05",
                    BestaetigtGegenueber::Lieferant => "Z06",
                };
                for (segment, stated) in [
                    (
                        format!("DTM+{qualifier}:{ende}?+00:303'"),
                        angaben.bestaetigtes_ende.is_some(),
                    ),
                    (
                        format!("DTM+157:{zum}{day}?+00:303'"),
                        angaben.abweichender_termin.is_some(),
                    ),
                    (
                        format!("DTM+Z01:{frist}:Z01'"),
                        angaben.kuendigungsfrist.is_some(),
                    ),
                    (
                        "DTM+Z10:0701:106'".to_owned(),
                        angaben.kuendigungsfrist.is_some() && frist == "03MT",
                    ),
                ] {
                    if wire.contains(&segment) != stated {
                        found.push(format!("{segment} stated: {stated}"));
                    }
                }
                if !found.is_empty() {
                    failures.push(format!(
                        "{expected} {} {frist} under {fv}:\n  {}\n  {wire}",
                        code.code,
                        found.join("\n  ")
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A Frist to the end of a quarter ends on a Monatserster 0 Uhr (Strom,
/// Bedingungen `[85]`/`[87]`).
#[test]
fn a_strom_frist_to_a_month_end_refuses_another_day() {
    let angaben = |day| mako_engine::lf_vorgang::Kuendigungsangaben {
        abweichender_termin: Some(day),
        kuendigungsfrist: Some("03MQ".to_owned().try_into().unwrap()),
        ..Default::default()
    };
    let refuse = |day| kuendigung_ablehnen(55_016, "A06", None, angaben(day));
    refuse(time::macros::date!(2027 - 06 - 30)).unwrap_err();
    refuse(time::macros::date!(2027 - 07 - 01)).unwrap();
}

/// The LFA refuses a Kündigung to the 01.01.2027 under `code`.
fn kuendigung_ablehnen(
    anfrage: u32,
    code: &str,
    bemerkung: Option<String>,
    angaben: mako_engine::lf_vorgang::Kuendigungsangaben,
) -> Result<PendingOutbox, mako_engine::error::WorkflowError> {
    if anfrage == 55_016 {
        let mut antwort = LfAntwort::ablehnung(code, "E_0614").with_kuendigungsangaben(angaben);
        antwort.bemerkung = bemerkung;
        return kuendigung_beantworten(false, antwort);
    }
    use mako_geli_gas::lieferbeginn::{
        GasSupplierChangeCommand as C, GasSupplierChangeState, GeliGasSupplierChangeWorkflow as W,
    };
    let state = GasSupplierChangeState::default();
    let out = W::handle(
        &state,
        C::ReceiveUtilmd {
            pid: pid(anfrage),
            sender: MarktpartnerCode::new(GNB_GAS),
            receiver: MarktpartnerCode::new(LFA_GAS),
            malo_id: MaLo::new(MALO),
            document_date: "20261201".to_owned(),
            process_date: "20270101".to_owned(),
            message_ref: MessageRef::new("GAS-2"),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::OffsetDateTime::UNIX_EPOCH,
            bilanzierungsmethode: None,
            vorgang: Box::new(LfVorgangsdaten {
                vorgangsnummer: Some("VG-44016".to_owned()),
                transaktionsgrund: Some("E03".to_owned()),
                ..LfVorgangsdaten::default()
            }),
            fallgruppe: None,
            gasqualitaet: None,
        },
    )?;
    let state = fold::<W>(state, &out.events);
    let out = W::handle(
        &state,
        C::SendAntwort {
            bilanzierungsbeginn: None,
            beendigung: None,
            accepted: false,
            antwort_code: code.to_owned(),
            antwort_ebd: None,
            bemerkung,
            obligations: vec![],
            displacements: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
            termin: None,
            kuendigungsangaben: angaben,
            ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
        },
    )?;
    Ok(the_utilmd(out.outbox))
}

/// The Gas LFA's Bestätigung Beendigung der Zuordnung states its own
/// Vertragsende in `DTM+93` (UTILMD AHB Gas 1.2 Kap. 5.7, S. 67) and passes
/// its profile.
#[test]
fn the_gas_lfa_bestaetigung_beendigung_passes_its_profile() {
    use mako_geli_gas::lieferbeginn::{
        GasSupplierChangeCommand as C, GasSupplierChangeState, GeliGasSupplierChangeWorkflow as W,
    };
    let parties = gas_parties();
    let pending = {
        let vorgang = LfVorgangsdaten {
            vorgangsnummer: Some("VG-44010".to_owned()),
            transaktionsgrund: Some("E03".to_owned()),
            ..LfVorgangsdaten::default()
        };
        let out = W::handle(
            &GasSupplierChangeState::default(),
            C::ReceiveUtilmd {
                pid: pid(44010),
                sender: MarktpartnerCode::new(GNB_GAS),
                receiver: MarktpartnerCode::new(LFA_GAS),
                malo_id: MaLo::new(MALO),
                document_date: "20261201".to_owned(),
                process_date: "20270101".to_owned(),
                message_ref: MessageRef::new("GAS-1"),
                validation_passed: true,
                validation_errors: vec![],
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                bilanzierungsmethode: None,
                vorgang: Box::new(vorgang),
                fallgruppe: None,
                gasqualitaet: None,
            },
        )
        .expect("the Anfrage is received");
        let state = fold::<W>(GasSupplierChangeState::default(), &out.events);
        let out = W::handle(
            &state,
            C::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: mako_engine::payload::Stammdaten::default(),
                termin: Some("20270331".to_owned()),
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
            },
        )
        .expect("the LFA answers");
        the_utilmd(out.outbox)
    };
    assert_eq!(pending.payload["pid"], 44011);
    let mut failures = Vec::new();
    for start in STARTS {
        let fv = started_on(start);
        let (_, found) = findings_with(&pending, &fv, &parties);
        if !found.is_empty() {
            failures.push(format!("44011 under {fv}:\n  {}", found.join("\n  ")));
        }
    }
    assert!(
        failures.is_empty(),
        "Gas answers short of their profile:\n{}",
        failures.join("\n")
    );
}

/// The Gas Stornierung and both answers (UTILMD AHB Gas 1.2 Kap. 5.2,
/// S. 25–28): the LF's 44022 on its own Anmeldung, and the GNB's 44023 and
/// 44024 — under every code of `G_0003` — on the Anmeldung it received.
fn gas_stornierung() -> Vec<(u32, String, PendingOutbox)> {
    use mako_geli_gas::lf_anmeldung::GasDocument;
    use mako_geli_gas::lieferbeginn::{
        GasSupplierChangeCommand as C, GasSupplierChangeState, GeliGasSupplierChangeWorkflow as W,
    };
    use mako_geli_gas::withdrawal::{Decision, Withdrawal};
    use mako_geli_gas::{
        GeliGasLfAnmeldungCommand, GeliGasLfAnmeldungData, GeliGasLfAnmeldungState,
        GeliGasLfAnmeldungWorkflow, StornoAblehnung,
    };
    let storno = GasDocument {
        number: "DOK-44022".to_owned(),
        transaction: "VG-44022".to_owned(),
    };
    let requested = GeliGasLfAnmeldungWorkflow::handle(
        &GeliGasLfAnmeldungState::Pending(GeliGasLfAnmeldungData {
            document: GasDocument {
                number: "DOK-44001".to_owned(),
                transaction: "VG-44001".to_owned(),
            },
            cancellation: None,
            pruefidentifikator: pid(44001),
            sender: MarktpartnerCode::new(LFA_GAS),
            receiver: MarktpartnerCode::new(GNB_GAS),
            malo_id: MaLo::new(MALO),
            process_date: "20270101".to_owned(),
        }),
        GeliGasLfAnmeldungCommand::RequestCancellation {
            document: storno.clone(),
        },
    )
    .expect("the LF withdraws its Anmeldung");
    let mut cases = vec![(44022, "Anfrage".to_owned(), the_utilmd(requested.outbox))];

    let received = W::handle(
        &GasSupplierChangeState::default(),
        C::ReceiveUtilmd {
            pid: pid(44001),
            sender: MarktpartnerCode::new(LFA_GAS),
            receiver: MarktpartnerCode::new(GNB_GAS),
            malo_id: MaLo::new(MALO),
            document_date: "20261201".to_owned(),
            process_date: "20270101".to_owned(),
            message_ref: MessageRef::new("GAS-4"),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::OffsetDateTime::UNIX_EPOCH,
            bilanzierungsmethode: None,
            vorgang: Box::new(LfVorgangsdaten {
                vorgangsnummer: Some("VG-44001".to_owned()),
                transaktionsgrund: Some("E03".to_owned()),
                ..LfVorgangsdaten::default()
            }),
            fallgruppe: None,
            gasqualitaet: None,
        },
    )
    .expect("the Anmeldung is received");
    let before = fold::<W>(GasSupplierChangeState::default(), &received.events);
    let withdrawal = Withdrawal {
        document: storno.clone(),
        original: "VG-44001".to_owned(),
        category: "E01".to_owned(),
        sender: MarktpartnerCode::new(LFA_GAS),
        receiver: MarktpartnerCode::new(GNB_GAS),
    };
    let withdrawn = W::handle(
        &before,
        C::ReceiveWithdrawal {
            request: withdrawal.clone(),
            message_ref: MessageRef::new("GAS-5"),
        },
    )
    .expect("the 44022 names the Anmeldung");
    let state = fold::<W>(before.clone(), &withdrawn.events);
    for (antwort, decision) in [
        (44023, Decision::Confirm),
        (
            44024,
            Decision::Refuse(StornoAblehnung::Sonstiges {
                bemerkung: "Sonstiges".to_owned(),
            }),
        ),
        (44024, Decision::Refuse(StornoAblehnung::Doppelmeldung)),
    ] {
        let name = format!("{decision:?}");
        let out = W::handle(
            &state,
            C::DecideWithdrawal {
                transaction: storno.transaction.clone(),
                decision,
            },
        )
        .expect("the GNB decides the 44022");
        cases.push((antwort, name, the_utilmd(out.outbox)));
    }

    // `ZE1` is not the operator's to choose: an answered Anmeldung refuses
    // the 44022 on receipt.
    let (tree, code) = {
        use mako_geli_gas::lieferbeginn::GasProcessVariant;
        let tree = GasProcessVariant::from_anfrage_pid(44001)
            .expect("a Gas Anfrage")
            .antwort_trees()[0];
        let (_, codes) = mako_pruefung::codes::CODELISTEN
            .iter()
            .find(|(id, _)| *id == tree)
            .expect("the tree is catalogued");
        let code = codes
            .iter()
            .find(|c| c.ist_zustimmung() == Some(false))
            .expect("the tree has an Ablehnung");
        (tree, code)
    };
    let answered = W::handle(
        &before,
        C::SendAntwort {
            bilanzierungsbeginn: None,
            beendigung: None,
            accepted: false,
            antwort_code: code.code.to_owned(),
            antwort_ebd: Some(tree.to_owned()),
            bemerkung: code.braucht_bemerkung.then(|| "Sonstiges".to_owned()),
            obligations: vec![],
            displacements: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
            termin: None,
            kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
            ablehnung: gas_ablehnung(code.code),
        },
    )
    .expect("the GNB refuses the Anmeldung");
    let late = W::handle(
        &fold::<W>(before, &answered.events),
        C::ReceiveWithdrawal {
            request: withdrawal,
            message_ref: MessageRef::new("GAS-6"),
        },
    )
    .expect("a late 44022 is received");
    cases.push((44024, "ZE1 on receipt".to_owned(), the_utilmd(late.outbox)));
    cases
}

#[test]
fn the_gas_stornierung_and_its_answers_pass_their_profile() {
    let mut failures = Vec::new();
    for (code, name, pending) in gas_stornierung() {
        assert_eq!(pending.payload["pid"], code, "{name}");
        let own = if code == 44022 { LFA_GAS } else { GNB_GAS };
        for start in STARTS {
            let fv = started_on(start);
            let (_, found) = findings_with(&pending, &fv, &gas_parties_as(own));
            if !found.is_empty() {
                failures.push(format!(
                    "{code} {name} under {fv}:\n  {}",
                    found.join("\n  ")
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "Gas Stornierung short of its profile:\n{}",
        failures.join("\n")
    );
}

/// The Gas Anfragen an answer of [`gas_antworten`] answers: the Anfrage, who
/// sent it, who answers, and a Transaktionsgrund its column admits.
const GAS_ANFRAGEN: &[(u32, &str, &str, &str)] = &[
    (44001, LFA_GAS, GNB_GAS, "E03"),
    (44004, LFA_GAS, GNB_GAS, "E01"),
    (44007, GNB_GAS, LFA_GAS, "Z33"),
    (44013, GNB_GAS, LFA_GAS, "Z36"),
];

/// The facts a 44003 states beside `code` — an Altlieferant refusing with
/// `Z12`, a nachfolgender Netzbetreiber, an Anmeldung in Bearbeitung.
fn gas_ablehnung(code: &str) -> mako_geli_gas::lieferbeginn::AnmeldungAblehnung {
    use mako_geli_gas::lieferbeginn::AnmeldungAblehnung;
    let dritter = || Some(MarktpartnerCode::new("9800000000002"));
    match code {
        "Z35" => AnmeldungAblehnung {
            lfa_antwortcode: Some("Z12".to_owned()),
            beteiligter: dritter(),
            ..AnmeldungAblehnung::default()
        },
        "A04" => AnmeldungAblehnung {
            beteiligter: dritter(),
            ..AnmeldungAblehnung::default()
        },
        "ZC5" => AnmeldungAblehnung {
            lieferbeginn_in_bearbeitung: Some(time::macros::date!(2027 - 02 - 01)),
            naechste_bearbeitung: Some(time::macros::date!(2026 - 12 - 08)),
            ..AnmeldungAblehnung::default()
        },
        _ => AnmeldungAblehnung::default(),
    }
}

/// Every answer to a [`GAS_ANFRAGEN`] Anfrage, under every code its
/// Entscheidungsbäume publish — the answer PID, what it is, and the outbox
/// entry or the workflow's refusal.
fn gas_antworten() -> Vec<(
    u32,
    String,
    Result<PendingOutbox, mako_engine::error::WorkflowError>,
)> {
    use mako_geli_gas::lieferbeginn::{
        GasProcessVariant, GasSupplierChangeCommand as C, GasSupplierChangeState,
        GeliGasSupplierChangeWorkflow as W, response_pid_for,
    };
    use mako_pruefung::codes::CODELISTEN;
    let mut cases = Vec::new();
    for &(anfrage, sender, receiver, grund) in GAS_ANFRAGEN {
        let variant = GasProcessVariant::from_anfrage_pid(anfrage).expect("a Gas Anfrage");
        let received = W::handle(
            &GasSupplierChangeState::default(),
            C::ReceiveUtilmd {
                pid: pid(anfrage),
                sender: MarktpartnerCode::new(sender),
                receiver: MarktpartnerCode::new(receiver),
                malo_id: MaLo::new(MALO),
                document_date: "20261201".to_owned(),
                process_date: "20270101".to_owned(),
                message_ref: MessageRef::new("GAS-3"),
                validation_passed: true,
                validation_errors: vec![],
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                bilanzierungsmethode: None,
                vorgang: Box::new(LfVorgangsdaten {
                    vorgangsnummer: Some(format!("VG-{anfrage}")),
                    transaktionsgrund: Some(grund.to_owned()),
                    ..LfVorgangsdaten::default()
                }),
                fallgruppe: None,
                gasqualitaet: None,
            },
        )
        .expect("the Anfrage is received");
        let state = fold::<W>(GasSupplierChangeState::default(), &received.events);
        for tree in variant.antwort_trees() {
            let (_, codes) = CODELISTEN
                .iter()
                .find(|(id, _)| id == tree)
                .expect("the tree is catalogued");
            for code in *codes {
                let accepted = code.ist_zustimmung().expect("a Zustimmung or an Ablehnung");
                // The Bestätigungen 44002 and 44014 carry the Marktlokation's
                // record from marktd and have their own cases in
                // [`EIGENE_TESTS`].
                if matches!(anfrage, 44_001 | 44_013) && accepted {
                    continue;
                }
                let antwort = response_pid_for(anfrage, accepted)
                    .expect("an answer PID")
                    .as_u32();
                let sent = W::handle(
                    &state,
                    C::SendAntwort {
                        bilanzierungsbeginn: None,
                        beendigung: None,
                        accepted,
                        antwort_code: code.code.to_owned(),
                        antwort_ebd: Some((*tree).to_owned()),
                        bemerkung: code.braucht_bemerkung.then(|| "Sonstiges".to_owned()),
                        obligations: vec![],
                        displacements: None,
                        stammdaten: mako_engine::payload::Stammdaten::default(),
                        termin: None,
                        kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                        ablehnung: if antwort == 44_003 {
                            gas_ablehnung(code.code)
                        } else {
                            mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default()
                        },
                    },
                )
                .map(|out| the_utilmd(out.outbox));
                cases.push((antwort, format!("{tree} {}", code.code), sent));
            }
        }
    }
    cases
}

/// The GeLi Gas answers pass their profile under every code their
/// Entscheidungsbaum publishes (UTILMD AHB Gas 1.2 Kap. 5.4–5.9): the GNB's
/// 44003 with the facts each code states (Kap. 5.6, S. 45–47, 65) and its
/// 44005/44006, the LF's 44008/44009 and its Ablehnung EoG 44015.
#[test]
fn every_gas_answer_passes_its_profile_under_every_code() {
    let mut failures = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for start in STARTS {
        let fv = started_on(start);
        for (expected, was, sent) in gas_antworten() {
            let pending = match sent {
                Ok(p) => p,
                Err(e) => {
                    failures.push(format!("{expected} {was}: {e}"));
                    continue;
                }
            };
            assert_eq!(pending.payload["pid"], expected, "{was}");
            seen.insert(expected);
            let own = if expected < 44_007 { GNB_GAS } else { LFA_GAS };
            let (_, found) = findings_with(&pending, &fv, &gas_parties_as(own));
            if !found.is_empty() {
                failures.push(format!(
                    "{expected} {was} under {fv}:\n  {}",
                    found.join("\n  ")
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} Gas answers short of their profile:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        GAS_ANTWORTEN,
        "the sweep renders each answer it claims"
    );
}

/// The answer PIDs [`gas_antworten`] renders.
const GAS_ANTWORTEN: &[u32] = &[44003, 44005, 44006, 44008, 44009, 44015];

/// The NB's three messages in the Sperrprozess under every code their trees
/// publish, in both Sparten: the answer to the order (19116/19117), the
/// Auftragsstatus (21039) and the answer to the Stornierung (19128/19129) —
/// ORDRSP AHB 1.1b Kap. 4.3.1–4.3.2, IFTSTA AHB 2.1 Kap. 7.2.
#[test]
fn every_answer_and_report_of_the_sperrende_nb_passes_its_profile() {
    let mut failures = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for start in STARTS {
        let fv = started_on(start);
        for (was, pending) in sperrung_nb::<mako_gpke::sperrung::SperrenStrom>(NB, LF, NB)
            .into_iter()
            .map(|c| (c, registry()))
            .chain(
                sperrung_nb::<mako_geli_gas::sperrung_nb::SperrenGas>(GNB_GAS, LFA_GAS, GNB_GAS)
                    .into_iter()
                    .map(|c| (c, gas_parties_as(GNB_GAS))),
            )
            .map(|((was, pending), parties)| (was, (pending, parties)))
        {
            let (pending, parties) = pending;
            seen.insert(pending.payload["pid"].as_u64().expect("a PID"));
            let (_, found) = findings_with(&pending, &fv, &parties);
            if !found.is_empty() {
                failures.push(format!("{was} under {fv}:\n  {}", found.join("\n  ")));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} messages short of their profile:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [19_116, 19_117, 19_128, 19_129, 21_039]
    );
}

/// Every message the NB of Sparte `S` sends in the Sperrprozess, by order and
/// code. The free texts are as a person types them: a quotation mark or a dash
/// outside ISO 8859-1 must not keep the message from being rendered.
fn sperrung_nb<S: mako_engine::sperrung_nb::SperrSparteNb>(
    nb: &str,
    lf: &str,
    msb: &str,
) -> Vec<(String, PendingOutbox)> {
    use mako_engine::payload::{Einzelkosten, Kostenspanne};
    use mako_engine::sperrung_nb::{
        Ausfuehrung, Baeume, SperrungNbCommand as C, SperrungNbState, SperrungNbWorkflow,
        StatusKopie, Vorgaben,
    };
    use mako_pruefung::codes::{Cluster, codes_im_cluster};

    let baeume = Baeume::of(S::SPARTE);
    let codes = |tree: &'static str| {
        [Cluster::Zustimmung, Cluster::Ablehnung]
            .into_iter()
            .flat_map(move |c| codes_im_cluster(tree, c))
    };
    let run = |state: &SperrungNbState, command: C| {
        SperrungNbWorkflow::<S>::handle(state, command).map(|out| {
            let next = fold::<SperrungNbWorkflow<S>>(state.clone(), &out.events);
            (next, out.outbox)
        })
    };
    let antwort =
        |code: &str, freitext: Option<&str>, kosten: Option<Einzelkosten>| C::SendAntwort {
            code: code.to_owned(),
            freitext: freitext.map(str::to_owned),
            kosten,
            message_ref: MessageRef::new("NBORDRSP1"),
        };
    let mut cases = Vec::new();
    let mut nimm = |was: String, outbox: Vec<PendingOutbox>| {
        cases.extend(
            outbox
                .into_iter()
                .filter(|m| matches!(&*m.message_type, "ORDRSP" | "IFTSTA"))
                .map(|m| (was.clone(), m)),
        );
    };
    for order in [17_115, 17_117] {
        let (offen, _) = run(
            &SperrungNbState::New,
            C::ReceiveSperrung {
                document_number: "LFORDERS1".to_owned(),
                content_digest: "digest".to_owned(),
                pid: pid(order),
                sender: MarktpartnerCode::new(lf),
                receiver: MarktpartnerCode::new(nb),
                location_id: MaLo::new(MALO),
                document_date: Some(time::macros::datetime!(2026-09-01 09:00 UTC)),
                message_ref: MessageRef::new("LF1"),
                vorgaben: Box::new(Vorgaben::default()),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("the order is received");
        for code in codes(baeume.auftrag(order)) {
            let freitext = code
                .braucht_bemerkung
                .then_some("Netzanschluss „bereits getrennt“");
            let kosten = |spanne| Einzelkosten {
                beschreibung: "Tiefbau – Netzanschluss".to_owned(),
                spanne,
            };
            let kosten = if order == 17_115 && code.code == "A09" {
                vec![
                    Some(kosten(None)),
                    Some(kosten(Some(Kostenspanne {
                        mindestbetrag: "100".to_owned(),
                        hoechstbetrag: "250.50".to_owned(),
                    }))),
                ]
            } else {
                vec![None]
            };
            for kosten in kosten {
                let was = format!("{order} {} {kosten:?}", code.code);
                let (_, outbox) =
                    run(&offen, antwort(code.code, freitext, kosten)).expect("answered");
                nimm(was, outbox);
            }
        }
        let zustimmung = if order == 17_115 { "A08" } else { "A03" };
        let (bestaetigt, _) = run(&offen, antwort(zustimmung, None, None)).expect("confirmed");
        for n in 0..=99 {
            let code = format!("A{n:02}");
            let reason = "Zugang verweigert – „nicht heute“ …".to_owned();
            for outcome in [
                Ausfuehrung::Executed {
                    completed_at: time::macros::datetime!(2026-09-14 09:30 UTC),
                    code: code.clone(),
                    note: None,
                },
                Ausfuehrung::Failed {
                    code: code.clone(),
                    reason: reason.clone(),
                },
                Ausfuehrung::Refused { code, reason },
            ] {
                if outcome.sts(S::SPARTE, order).is_none() {
                    continue;
                }
                let was = format!("{order} {outcome:?}");
                let report = C::ReportAusfuehrung {
                    outcome,
                    message_ref: MessageRef::new("NBIFTSTA1"),
                    msb: Some(StatusKopie {
                        mp_id: MarktpartnerCode::new(msb),
                        message_ref: MessageRef::new("NBIFTSTA2"),
                    }),
                };
                nimm(was, run(&bestaetigt, report).expect("reported").1);
            }
        }
        let (abgelehnt, _) =
            run(&offen, antwort("A99", Some("Netzanschluss getrennt"), None)).expect("refused");
        for (stand, state) in [("bestätigt", &bestaetigt), ("abgelehnt", &abgelehnt)] {
            let (state, _) = run(
                state,
                C::ReceiveStornierung {
                    pid: pid(39_000),
                    document_number: "LFORDCHG1".to_owned(),
                    sender: MarktpartnerCode::new(lf),
                    message_ref: MessageRef::new("LF2"),
                    received_at: time::macros::datetime!(2026-09-02 09:00 UTC),
                },
            )
            .expect("the Stornierung is received");
            for code in codes(baeume.stornierung) {
                let answer = C::SendStornierungsantwort {
                    code: code.code.to_owned(),
                    message_ref: MessageRef::new("NBORDRSP2"),
                };
                // Prüfschritt 1–2 give each code one kind of order.
                if let Ok((_, outbox)) = run(&state, answer) {
                    nimm(format!("39000 zu {stand} {order}, {}", code.code), outbox);
                }
            }
        }
    }
    cases
}

/// PIDs a dedicated test proves sendable beside [`SWEEP`] — the repository
/// path of its file and its name. Only a test that renders the PID and holds
/// it to `is_sendable` (or an empty finding list) counts: an errors-only check
/// lets a Formatbedingung warning through, and a counterparty stand-in proves
/// nothing makod sends.
const EIGENE_TESTS: &[(u32, &str, &str)] = &[
    (
        13003,
        "services/makod/tests/it/mscons_conformance.rs",
        "summenzeitreihe_conforms",
    ),
    (
        13015,
        "services/makod/tests/it/mscons_conformance.rs",
        "arbeit_leistungsmaximum_vor_lieferbeginn_conforms",
    ),
    (
        13016,
        "services/makod/tests/it/mscons_conformance.rs",
        "energiemenge_und_leistungsmaximum_conforms",
    ),
    (
        13017,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "a_zaehlerstand_anfrage_is_answered_with_a_sendable_13017",
    ),
    (
        13018,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "an_anfrage_von_werten_is_answered_with_a_sendable_lastgang",
    ),
    (
        13019,
        "services/makod/tests/it/mscons_conformance.rs",
        "energiemenge_conforms",
    ),
    (
        13023,
        "services/makod/tests/it/mscons_conformance.rs",
        "redispatch_ausfallarbeit_summenzeitreihe_conforms",
    ),
    (
        13025,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "an_anfrage_von_werten_is_answered_with_a_sendable_lastgang",
    ),
    (
        13027,
        "services/makod/tests/it/e2e_mscons_values_reach_the_erp.rs",
        "the_rendered_13027_passes_its_own_ahb_rules",
    ),
    (
        15003,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "esa_quotes_requires_a_priced_offer_with_a_bindungsfrist",
    ),
    (
        17001,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "the_requesting_orders_render_their_columns",
    ),
    (
        17004,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "the_requesting_orders_render_their_columns",
    ),
    (
        17006,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_beendigung_der_rechnungsabwicklung_renders_its_17006_column",
    ),
    (
        17007,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_orders_esa_17007_17008_are_mig_conformant",
    ),
    (
        17008,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_orders_esa_17007_17008_are_mig_conformant",
    ),
    (
        17009,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "the_requesting_orders_render_their_columns",
    ),
    (
        17011,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "a_command_sent_17011_is_resumed_by_its_19005",
    ),
    (
        17101,
        "services/makod/tests/it/e2e_geli_geschaeftsdatenanfrage.rs",
        "an_outbound_17101_is_resumed_by_the_44035",
    ),
    (
        17102,
        "services/makod/src/orchestrator/commands_api/geli_frist_tests.rs",
        "each_electricity_reading_product_matches_its_order_point_period_and_parties",
    ),
    (
        17103,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "a_rendered_datenabruf_orders_carries_its_zeitspanne",
    ),
    (
        17113,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "reading_complaint_matches_the_delivered_meter_register_and_its_rejection",
    ),
    (
        17115,
        "services/makod/tests/it/e2e_sperrung_storno_routing.rs",
        "a_gas_supplier_order_writes_each_timing_and_requires_a_dated_success_report",
    ),
    (
        17117,
        "services/makod/tests/it/e2e_sperrung_storno_routing.rs",
        "a_gas_supplier_order_writes_each_timing_and_requires_a_dated_success_report",
    ),
    (
        17132,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "the_anfrage_sends_17132_and_the_inbound_55035_resumes_it",
    ),
    (
        17201,
        "services/makod/tests/it/orders_columns.rs",
        "every_mabis_anforderung_renders_a_sendable_column",
    ),
    (
        17202,
        "services/makod/tests/it/orders_columns.rs",
        "every_mabis_anforderung_renders_a_sendable_column",
    ),
    (
        17203,
        "services/makod/tests/it/orders_columns.rs",
        "every_mabis_anforderung_renders_a_sendable_column",
    ),
    (
        17204,
        "services/makod/tests/it/orders_columns.rs",
        "every_mabis_anforderung_renders_a_sendable_column",
    ),
    (
        17205,
        "services/makod/tests/it/orders_columns.rs",
        "every_mabis_anforderung_renders_a_sendable_column",
    ),
    (
        17206,
        "services/makod/tests/it/orders_columns.rs",
        "the_uebersicht_2_anforderungen_render_their_columns",
    ),
    (
        17207,
        "services/makod/tests/it/orders_columns.rs",
        "the_uebersicht_2_anforderungen_render_their_columns",
    ),
    (
        17208,
        "services/makod/tests/it/orders_columns.rs",
        "the_uebersicht_2_anforderungen_render_their_columns",
    ),
    (
        17210,
        "services/makod/tests/it/orders_columns.rs",
        "the_uebersicht_2_anforderungen_render_their_columns",
    ),
    (
        17211,
        "services/makod/tests/it/orders_columns.rs",
        "a_profil_reklamation_renders_a_sendable_17211",
    ),
    (
        19001,
        "services/makod/src/orchestrator/edifact_renderer/wim_geraetewechsel_antwort_tests.rs",
        "a_bestellung_answer_carries_the_ausfuehrungsdatum_and_passes_its_column",
    ),
    (
        19002,
        "services/makod/src/orchestrator/edifact_renderer/wim_geraetewechsel_antwort_tests.rs",
        "a_bestellung_answer_carries_the_ausfuehrungsdatum_and_passes_its_column",
    ),
    (
        19003,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_weiterverpflichtung_answers_name_the_orders_and_the_abmeldetermin",
    ),
    (
        19004,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_weiterverpflichtung_answers_name_the_orders_and_the_abmeldetermin",
    ),
    (
        19009,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_rechnungsabwicklung_answers_carry_their_column",
    ),
    (
        19010,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_rechnungsabwicklung_answers_carry_their_column",
    ),
    (
        19011,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_ordrsp_esa_answers_are_mig_conformant",
    ),
    (
        19012,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_ordrsp_esa_answers_are_mig_conformant",
    ),
    (
        19013,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_ordrsp_esa_answers_are_mig_conformant",
    ),
    (
        19014,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_ordrsp_esa_answers_are_mig_conformant",
    ),
    (
        19015,
        "services/makod/src/orchestrator/edifact_renderer/wim_geraetewechsel_antwort_tests.rs",
        "a_zb4_answer_renders_an_ordrsp_19015_that_passes_its_column",
    ),
    (
        19016,
        "services/makod/src/orchestrator/edifact_renderer/wim_geraetewechsel_antwort_tests.rs",
        "an_e17_refusal_renders_an_ordrsp_19016_that_passes_its_column",
    ),
    (
        19101,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "the_nb_refuses_with_an_ahb_valid_ordrsp_19101",
    ),
    (
        19116,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_answer_and_report_of_the_sperrende_nb_passes_its_profile",
    ),
    (
        19117,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_answer_and_report_of_the_sperrende_nb_passes_its_profile",
    ),
    (
        19118,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "an_ordrsp_and_an_orders_with_a_profile_defect_are_refused_at_the_door",
    ),
    (
        19123,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "a_received_17122_is_answered_on_19123_with_its_utilts_reference",
    ),
    (
        19128,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_answer_and_report_of_the_sperrende_nb_passes_its_profile",
    ),
    (
        19129,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_answer_and_report_of_the_sperrende_nb_passes_its_profile",
    ),
    (
        19130,
        "services/makod/src/orchestrator/commands_api/msb_antworten_tests.rs",
        "configuration_correction_requires_an_exact_planned_minute",
    ),
    (
        21009,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "every_gesamtvorgang_iftsta_renders_its_own_column",
    ),
    (
        21010,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "every_gesamtvorgang_iftsta_renders_its_own_column",
    ),
    (
        21011,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "a_refused_zuordnung_renders_a_sendable_21011_to_three_recipients",
    ),
    (
        21012,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "every_gesamtvorgang_iftsta_renders_its_own_column",
    ),
    (
        21013,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "an_unreported_msb_wechsel_renders_a_sendable_21013",
    ),
    (
        21025,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_wmsbs_scheitermeldung_renders_its_21027_column",
    ),
    (
        21027,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_wmsbs_scheitermeldung_renders_its_21027_column",
    ),
    (
        21029,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "each_21029_renders_the_addressed_column_under_its_own_fv",
    ),
    (
        21030,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_ersteinbau_answers_name_the_vorabinformation",
    ),
    (
        21031,
        "services/makod/src/orchestrator/edifact_renderer/wim_answer_columns_tests.rs",
        "the_ersteinbau_answers_name_the_vorabinformation",
    ),
    (
        21039,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_answer_and_report_of_the_sperrende_nb_passes_its_profile",
    ),
    (
        21042,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_iftsta_21042_beendigung_is_mig_conformant",
    ),
    (
        21047,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "a_bearbeitungsstand_renders_a_sendable_21047",
    ),
    (
        23012,
        "services/makod/tests/it/e2e_outbox_render_contract.rs",
        "wim_inspection_result_preserves_the_reviewed_doc_and_reference",
    ),
    (
        25001,
        "services/makod/src/orchestrator/edifact_renderer/utilts.rs",
        "a_berechnungsformel_passes_its_profile",
    ),
    (
        25010,
        "services/makod/src/orchestrator/edifact_renderer/utilts.rs",
        "an_antwort_auf_berechnungsformel_passes_its_profile",
    ),
    (
        29001,
        "services/makod/src/orchestrator/commands_api/invoic_stellen_tests.rs",
        "correctness_notice_uses_the_retained_invoice_and_refuses_invalid_input",
    ),
    (
        31001,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31001_abschlagsrechnung_validates_and_round_trips",
    ),
    (
        31002,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31002_with_two_positions_at_19_percent_validates_and_round_trips",
    ),
    (
        31004,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "the_storno_references_its_original_and_negates_every_amount",
    ),
    (
        31005,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31005_mmm_rechnung_validates_and_round_trips",
    ),
    (
        31006,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31006_selbst_ausgestellte_mmm_rechnung_validates_and_round_trips",
    ),
    (
        31009,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31009_msb_rechnung_validates_and_round_trips",
    ),
    (
        31011,
        "services/makod/src/orchestrator/invoic_ausgang.rs",
        "a_31011_rechnung_fuer_sperren_validates_and_round_trips",
    ),
    (
        33001,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "a_zahlungsavis_states_no_antwortcode",
    ),
    (
        33004,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "a_remadv_carries_its_pid_and_the_invoice_it_answers",
    ),
    (
        35003,
        "services/makod/tests/it/e2e_esa_werteanfrage_reqote.rs",
        "the_msb_receives_the_complete_smgw_target_from_the_requested_line",
    ),
    (
        39000,
        "services/makod/tests/it/e2e_sperrung_storno_routing.rs",
        "a_confirmed_supplier_order_can_be_cancelled_in_both_sparten",
    ),
    (
        39002,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "render_ordchg_39002_is_mig_conformant_and_carries_no_loc",
    ),
    (
        44001,
        "services/makod/src/orchestrator/commands_api/geli_lf_anmeldung_tests.rs",
        "a_44001_from_a_full_contract_passes_its_profile",
    ),
    (
        44002,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "confirmed_gas_application_commits_both_wire_messages_or_neither",
    ),
    (
        44004,
        "services/makod/src/orchestrator/commands_api/probe_tests.rs",
        "a_passing_rehearsal_writes_nothing_and_names_every_segment",
    ),
    (
        44007,
        "services/makod/tests/it/e2e_gnb_antwort_gas.rs",
        "each_decommission_answer_matches_the_issued_notice",
    ),
    (
        44010,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "geli_beendigung_zuordnung_anfragen_renders_a_44010_its_profile_accepts",
    ),
    (
        44011,
        "services/makod/tests/it/outbound_conformance.rs",
        "the_gas_lfa_bestaetigung_beendigung_passes_its_profile",
    ),
    (
        44012,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "the_lfa_widerspruch_resumes_the_gas_anmeldung",
    ),
    (
        44013,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "geli_eog_anmelden_renders_a_44013_its_profile_accepts",
    ),
    (
        44014,
        "services/makod/tests/it/outbound_conformance.rs",
        "the_gas_bestaetigung_eog_passes_its_profile",
    ),
    (
        44016,
        "services/makod/src/orchestrator/commands_api/geli_lf_anmeldung_tests.rs",
        "a_44016_goes_to_the_altlieferant_and_passes_its_profile",
    ),
    (
        44017,
        "services/makod/src/orchestrator/commands_api/geli_lf_anmeldung_tests.rs",
        "the_altlieferants_44017_carries_its_stammdaten_and_passes_its_profile",
    ),
    (
        44018,
        "services/makod/tests/it/outbound_conformance.rs",
        "every_ablehnung_kuendigung_states_the_contract_facts_of_its_code",
    ),
    (
        44024,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "the_gnb_refuses_an_unmatched_gas_stornierung_with_utilmd_44024",
    ),
    (
        44035,
        "services/makod/tests/it/e2e_geli_geschaeftsdatenanfrage.rs",
        "the_44035_is_built_from_marktds_record_and_passes_its_profile",
    ),
    (
        44036,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "gas_information_queues_once_for_its_original_application_reference",
    ),
    (
        44037,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "confirmed_gas_application_commits_both_wire_messages_or_neither",
    ),
    (
        44038,
        "services/makod/tests/it/e2e_gnb_lf_combined_gas.rs",
        "confirmed_gas_application_commits_both_wire_messages_or_neither",
    ),
    (
        44109,
        "services/makod/src/orchestrator/commands_api/geli_stammdaten_aenderung_tests.rs",
        "the_lf_sends_a_44109_its_column_accepts",
    ),
    (
        44111,
        "services/makod/src/orchestrator/commands_api/geli_stammdaten_aenderung_tests.rs",
        "each_gas_change_answer_names_its_own_received_transaction",
    ),
    (
        44112,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "the_gnb_sends_a_44112_with_marktds_changed_groups",
    ),
    (
        44113,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "an_msb_deployment_answers_a_44113",
    ),
    (
        44115,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "an_msb_deployment_answers_a_44113",
    ),
    (
        44119,
        "services/makod/src/orchestrator/commands_api/geli_stammdaten_aenderung_tests.rs",
        "each_gas_change_answer_names_its_own_received_transaction",
    ),
    (
        44120,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "the_lf_sends_a_44120_with_its_bilanzkreis",
    ),
    (
        44121,
        "services/makod/src/orchestrator/edifact_renderer/gas_aenderung_antwort_tests.rs",
        "every_antwort_auf_aenderung_renders_its_code_and_passes_its_column",
    ),
    (
        44123,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "the_gnb_sends_a_44123_with_its_sg8_whole",
    ),
    (
        44137,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44138,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_lf_answers_a_44137_with_its_own_facts",
    ),
    (
        44139,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44140,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44142,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_44142_states_turnusablesung_and_netznutzung",
    ),
    (
        44143,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44147,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44148,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44150,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44151,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_lf_answers_a_44150_with_its_bilanzkreis_or_refuses_it",
    ),
    (
        44152,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_lf_answers_a_44150_with_its_bilanzkreis_or_refuses_it",
    ),
    (
        44156,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44157,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_44157_carries_marktds_prognosegrundlage_on_zg2_and_zg4",
    ),
    (
        44161,
        "services/makod/src/orchestrator/commands_api/geli_stammdaten_aenderung_tests.rs",
        "each_gas_change_answer_names_its_own_received_transaction",
    ),
    (
        44162,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44165,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44166,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44175,
        "services/makod/tests/it/e2e_gas_stammdatenaenderung.rs",
        "the_gnb_sends_a_44175_with_every_messlokation",
    ),
    (
        44176,
        "services/makod/src/orchestrator/edifact_renderer/gas_aenderung_antwort_tests.rs",
        "every_antwort_auf_aenderung_renders_its_code_and_passes_its_column",
    ),
    (
        44180,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "each_gas_inquiry_reply_requires_its_issued_original",
    ),
    (
        44181,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_marktlokationsstruktur_is_answered_44181_or_refused_44182",
    ),
    (
        44182,
        "services/makod/tests/it/e2e_gas_anfrage_antworten.rs",
        "the_marktlokationsstruktur_is_answered_44181_or_refused_44182",
    ),
    (
        55001,
        "services/makod/tests/it/e2e_loopback.rs",
        "loopback_round_trip_spawns_process",
    ),
    (
        55002,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "a_bounded_confirmation_restates_both_the_end_and_its_reason",
    ),
    (
        55003,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "every_derived_antwort_pid_passes_the_ahb",
    ),
    (
        55004,
        "services/makod/src/orchestrator/commands_api/gpke_lf_anmeldung_tests.rs",
        "a_55004_from_the_door_passes_its_profile",
    ),
    (
        55005,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "every_derived_antwort_pid_passes_the_ahb",
    ),
    (
        55006,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "every_derived_antwort_pid_passes_the_ahb",
    ),
    (
        55007,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "an_unanswered_55007_ends_the_zuordnung_at_its_window",
    ),
    (
        55008,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "an_answered_55007_runs_to_its_zustimmung",
    ),
    (
        55010,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "the_lieferbeginn_meldepflichten_ride_the_abmeldeanfrage",
    ),
    (
        55011,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "the_55011_releases_only_the_inquiry_named_by_its_parties_and_reference",
    ),
    (
        55012,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "the_55012_refuses_only_the_inquiry_named_by_its_parties_and_reference",
    ),
    (
        55013,
        "services/makod/tests/it/outbound_conformance.rs",
        "the_strom_anmeldung_eog_goes_out_in_the_release_of_its_day",
    ),
    (
        55014,
        "services/makod/tests/it/outbound_conformance.rs",
        "the_strom_bestaetigung_eog_passes_its_profile",
    ),
    (
        55016,
        "services/makod/src/orchestrator/commands_api/gpke_lf_anmeldung_tests.rs",
        "a_55016_goes_to_the_altlieferant_and_passes_its_profile",
    ),
    (
        55022,
        "services/makod/src/orchestrator/commands_api/gpke_lf_anmeldung_tests.rs",
        "the_lf_withdraws_an_unanswered_anfrage_and_applies_the_addressed_answer",
    ),
    (
        55023,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "the_stornierung_answers_render_as_utilmd_with_their_pid",
    ),
    (
        55024,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "the_stornierung_answers_render_as_utilmd_with_their_pid",
    ),
    (
        55035,
        "services/makod/tests/it/e2e_gpke_gda_marktd.rs",
        "the_55035_is_built_from_the_buendel_marktd_holds",
    ),
    (
        55036,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "the_zuordnungsmeldungen_render_as_their_ahb_columns",
    ),
    (
        55037,
        "services/makod/src/orchestrator/edifact_renderer/mod.rs",
        "the_zuordnungsmeldungen_render_as_their_ahb_columns",
    ),
    (
        55038,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "a_stilllegung_ends_the_msb_and_cancels_lfz_and_msbz",
    ),
    (
        55063,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55071,
        "services/makod/tests/it/e2e_mabis_zuordnungsermaechtigung.rs",
        "the_bkvs_55071_reaches_the_nb_and_is_recorded_there",
    ),
    (
        55077,
        "services/makod/tests/it/e2e_gpke_anmeldung_conformance.rs",
        "a_hundred_percent_anmeldung_carries_the_bilanzkreis_alone",
    ),
    (
        55078,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "every_derived_antwort_pid_passes_the_ahb",
    ),
    (
        55080,
        "services/makod/tests/it/e2e_gpke_antwort_conformance.rs",
        "every_derived_antwort_pid_passes_the_ahb",
    ),
    (
        55173,
        "services/makod/src/orchestrator/commands_api/lokationsbuendel_aenderung.rs",
        "a_standard_buendel_becomes_a_55173_its_column_accepts",
    ),
    (
        55203,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55206,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55209,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55212,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55235,
        "services/makod/tests/it/e2e_mabis_listen.rs",
        "the_zp_sender_indexes_the_transaction_that_reaches_the_wire",
    ),
    (
        55238,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55239,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55240,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55241,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55242,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55243,
        "services/makod/src/orchestrator/commands_api/outbound_answer_tests.rs",
        "modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline",
    ),
    (
        55600,
        "services/makod/tests/it/e2e_gpke_neuanlage.rs",
        "a_55600_names_its_kunde",
    ),
    (
        55601,
        "services/makod/tests/it/e2e_gpke_neuanlage.rs",
        "posting_a_55601_renders_a_profile_conformant_anmeldung",
    ),
    (
        55611,
        "services/makod/tests/it/e2e_gpke_nb_lieferende.rs",
        "a_stilllegung_ends_the_msb_and_cancels_lfz_and_msbz",
    ),
];

/// Published PIDs mako sends no message of, each with the Anwendungsfall the
/// Anwendungsübersicht der Prüfidentifikatoren 4.0 (Tabelle 1) gives it,
/// ascending. The criterion is the code's, not the role's: no door of
/// `commands_api/registry.rs` and no workflow outbox writes the PID —
/// [`no_door_or_workflow_names_a_pid_mako_does_not_send`] reads the sources
/// for it. A PID moves to [`OHNE_FALL`] or to a case with the change that
/// first emits it.
const NICHT_GESENDET: &[(u32, &str)] = &[
    (
        13026,
        "EEG-Überführungszeitreihe aufgrund Ausfallarbeit, BIKO → BKV / NB: no door issues it",
    ),
    (
        13028,
        "Grundlage POG-Ermittlung, NB → MSB (GPKE Teil 4): no door issues it",
    ),
    (
        17301,
        "Anforderung von Stammdaten bzw. Messwerten, RB HKN-R → NB: no HKN-R workflow",
    ),
    (
        19301,
        "Ablehnung der Anforderung, NB → RB HKN-R: no HKN-R workflow",
    ),
    (
        19302,
        "Bestätigung der Anforderung zum Beenden des Abos, NB → RB HKN-R: no HKN-R workflow",
    ),
    (
        21028,
        "Informationsmeldung, MSB → NB (GeLi Gas, gescheiterte Auslesung): no door issues it",
    ),
    (
        21035,
        "Rückmeldung auf Lieferschein, LF → NB (GPKE Teil 2): no door issues it",
    ),
    (
        21040,
        "Info Entsperrauftrag, NB → MSB (Entsperren auf Anweisung des LF): no door issues it",
    ),
    (
        21045,
        "EnFG Informationen, LF → NB (GPKE Teil 4): no door issues it",
    ),
    (
        29002,
        "Ablehnung IFTSTA, NB → LF (GPKE Teil 2, Lieferschein): no door issues it",
    ),
    (
        44101,
        "Stammdaten zur Messlokation, NBN → MSB: mako-nbw has no workflow",
    ),
    (
        44102,
        "Aktualisierte Stammdaten zur Messlokation, NBN → MSB: mako-nbw has no workflow",
    ),
    (
        44103,
        "Stammdaten zur verbrauchenden Marktlokation, NBN → LF: mako-nbw has no workflow",
    ),
    (
        44104,
        "Aktualisierte Stammdaten zur verbrauchenden Marktlokation, NBN → LF: mako-nbw has no workflow",
    ),
    (
        44105,
        "Ablehnung auf Stammdaten zur verbrauchenden Marktlokation, LF → NBN: mako-nbw has no workflow",
    ),
    (
        55074,
        "Stammdaten auf eine ORDERS, NB → RB HKN-R: no HKN-R workflow",
    ),
    (
        55075,
        "Stammdaten aufgrund einer Änderung, NB → RB HKN-R: no HKN-R workflow",
    ),
    (
        55076,
        "Antwort auf Stammdatenänderung, RB HKN-R → NB: no HKN-R workflow",
    ),
    (
        55690,
        "Lokationsbündelstruktur und DB, NBA → NBN: mako-nbw has no workflow",
    ),
];

/// Published PIDs no case of this module renders and validates yet and that
/// are not shown to be unsent, ascending: code of a `mako-*` crate or of
/// makod's doors and renderers names each — inbound routing and the
/// answer-rule tables included, so an entry is not thereby one mako emits —
/// and [`no_door_or_workflow_names_a_pid_mako_does_not_send`] holds it to
/// that. It only shrinks.
const OHNE_FALL: &[u32] = &[
    13002, 13005, 13006, 13007, 13008, 13009, 13010, 13011, 13012, 13013, 13014, 13020, 13021,
    13022, 15001, 15002, 15004, 15005, 17002, 17005, 17104, 17110, 17116, 17118, 17120, 17121,
    17122, 17123, 17126, 17128, 17129, 17130, 17131, 17133, 17134, 17135, 17209, 19005, 19006,
    19007, 19102, 19103, 19104, 19110, 19114, 19119, 19120, 19121, 19124, 19127, 19131, 19132,
    19133, 19204, 21000, 21001, 21002, 21003, 21004, 21005, 21007, 21018, 21032, 21033, 21036,
    21037, 21038, 21043, 21044, 23001, 23003, 23004, 23005, 23008, 23009, 23011, 25004, 25005,
    25006, 25007, 25008, 25009, 27001, 27002, 27003, 31003, 31007, 31008, 31010, 33002, 33003,
    35001, 35002, 35004, 35005, 37000, 37001, 37002, 37003, 37004, 37005, 37006, 37008, 37009,
    37010, 37011, 37012, 37013, 37014, 39001, 44019, 44020, 44021, 44060, 44116, 44117, 44124,
    44145, 44146, 44149, 44159, 44160, 44163, 44164, 44167, 44183, 55009, 55060, 55062, 55064,
    55065, 55066, 55067, 55069, 55070, 55072, 55073, 55095, 55109, 55110, 55126, 55136, 55137,
    55156, 55175, 55177, 55180, 55194, 55195, 55196, 55197, 55198, 55199, 55200, 55201, 55202,
    55204, 55205, 55207, 55208, 55210, 55211, 55213, 55214, 55218, 55220, 55223, 55224, 55225,
    55227, 55230, 55232, 55236, 55237, 55553, 55555, 55557, 55559, 55607, 55613, 55614, 55615,
    55616, 55617, 55618, 55619, 55620, 55621, 55622, 55623, 55624, 55625, 55626, 55627, 55628,
    55629, 55630, 55632, 55633, 55634, 55635, 55636, 55638, 55639, 55640, 55641, 55642, 55643,
    55644, 55645, 55646, 55647, 55648, 55649, 55650, 55651, 55652, 55653, 55654, 55655, 55656,
    55657, 55658, 55659, 55660, 55661, 55662, 55663, 55664, 55665, 55666, 55667, 55669, 55670,
    55671, 55672, 55673, 55674, 55675, 55684, 55685, 55686, 55687, 55688, 55689, 55691, 55692,
    55693, 55694, 70095, 70096,
];

/// The cases — [`SWEEP`], [`GAS_ANTWORTEN`], [`EIGENE_TESTS`], [`msb_wechsel`] and
/// [`gas_stornierung`] — cover the published inventory but for
/// [`NICHT_GESENDET`] and [`OHNE_FALL`], exactly: every published PID stands
/// in one of the three and no other, so a PID with a case is struck from its
/// list, and a PID the next edition publishes is given a case or named.
#[test]
fn every_published_pid_has_a_case_or_is_named() {
    use std::collections::BTreeSet;
    let published: BTreeSet<u32> = edi_energy::kommunikation::veroeffentlichte_pids()
        .map(|(pid, _)| pid)
        .collect();
    let covered: BTreeSet<u32> = SWEEP
        .iter()
        .map(|(pid, _)| *pid)
        .chain(GAS_ANTWORTEN.iter().copied())
        .chain(EIGENE_TESTS.iter().map(|(pid, _, _)| *pid))
        .chain(msb_wechsel(true).into_iter().map(|(pid, ..)| pid))
        .chain(gas_stornierung().into_iter().map(|(pid, ..)| pid))
        .collect();
    let owed: BTreeSet<u32> = OHNE_FALL.iter().copied().collect();
    let unsent: BTreeSet<u32> = NICHT_GESENDET.iter().map(|(pid, _)| *pid).collect();
    assert!(
        OHNE_FALL.windows(2).all(|w| w[0] < w[1]),
        "OHNE_FALL is ascending and names each PID once"
    );
    assert!(
        NICHT_GESENDET.windows(2).all(|w| w[0].0 < w[1].0),
        "NICHT_GESENDET is ascending and names each PID once"
    );
    let unreasoned: Vec<_> = NICHT_GESENDET
        .iter()
        .filter(|(_, reason)| reason.trim().is_empty())
        .collect();
    assert!(unreasoned.is_empty(), "no reason: {unreasoned:?}");
    let both: Vec<_> = owed.intersection(&unsent).collect();
    assert!(
        both.is_empty(),
        "a PID is either owed or not sent, not both: {both:?}"
    );
    let named: BTreeSet<u32> = owed.union(&unsent).copied().collect();
    let struck: Vec<_> = covered.intersection(&named).collect();
    assert!(
        struck.is_empty(),
        "these PIDs have a case — strike them from OHNE_FALL or NICHT_GESENDET: {struck:?}"
    );
    let unknown: Vec<_> = covered
        .union(&named)
        .filter(|p| !published.contains(p))
        .collect();
    assert!(
        unknown.is_empty(),
        "these PIDs are not published: {unknown:?}"
    );
    let open: Vec<_> = published
        .difference(&covered)
        .filter(|p| !named.contains(p))
        .collect();
    assert!(
        open.is_empty(),
        "these published PIDs have no case and are not named: {open:?}"
    );
}

/// Where a PID that goes out is named in code: the workflow crates, whose
/// outbox entries carry it, and makod's doors and renderers.
const SENDING_SOURCES: &[&str] = &["crates", "services/makod/src/orchestrator"];

/// Files the guard must have read, one per kind of source: a workflow crate,
/// makod's command door and a renderer. A moved root that leaves one unread
/// fails here.
const SENDING_SOURCES_READ: &[&str] = &[
    "crates/mako-gpke/src/lib.rs",
    "services/makod/src/orchestrator/commands_api/registry.rs",
    "services/makod/src/orchestrator/edifact_renderer/utilmd.rs",
];

/// [`NICHT_GESENDET`] holds: no code of a workflow crate (`crates/mako-*/src`)
/// and none of makod's doors and renderers names one of its PIDs. Comments,
/// literals and `#[cfg(test)]` items do not count — a routing table that says
/// in prose whose PID it is names nothing. A PID a change starts to emit
/// fails here until it leaves the list.
///
/// [`OHNE_FALL`] holds the other way round: the same code names each of its
/// PIDs in at least one file. One that no code names is not owed a case; it
/// belongs in [`NICHT_GESENDET`] with its reason.
#[test]
fn no_door_or_workflow_names_a_pid_mako_does_not_send() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in SENDING_SOURCES {
        rust_sources(&root.join(dir), &mut files);
    }
    files.retain(|path| {
        let path = path.strip_prefix(&root).expect("under the root");
        let text = path.to_string_lossy();
        let workflow_crate = path
            .components()
            .nth(1)
            .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with("mako-"));
        (text.starts_with("services") || (workflow_crate && text.contains("/src/")))
            && !text.ends_with("tests.rs")
    });
    assert!(
        files.len() > 100,
        "the workflow crates and makod's orchestrator are read: {}",
        files.len()
    );
    for dir in SENDING_SOURCES {
        assert!(
            files.iter().any(|path| path.starts_with(root.join(dir))),
            "no source file is read under `{dir}`"
        );
    }
    for file in SENDING_SOURCES_READ {
        assert!(
            files.contains(&root.join(file)),
            "`{file}` is not among the files read"
        );
    }
    let mut named = Vec::new();
    let mut unnamed: std::collections::BTreeSet<u32> = OHNE_FALL.iter().copied().collect();
    for path in &files {
        let code = without_test_items(&code_only(
            &std::fs::read_to_string(path).expect("a source file"),
        ));
        for (pid, _) in NICHT_GESENDET {
            if names_pid(&code, *pid) {
                named.push(format!("{pid} in {}", path.display()));
            }
        }
        strike_named(&mut unnamed, &code);
    }
    assert!(
        named.is_empty(),
        "code names a PID listed as not sent — give it a case or move it to OHNE_FALL: {named:#?}"
    );
    assert!(
        unnamed.is_empty(),
        "no code names these PIDs of OHNE_FALL — move each to NICHT_GESENDET with its reason: \
         {unnamed:?}"
    );
}

/// Remove from `unnamed` every PID that `code` — comments, literals and test
/// items already out — names.
fn strike_named(unnamed: &mut std::collections::BTreeSet<u32>, code: &str) {
    unnamed.retain(|pid| !names_pid(code, *pid));
}

/// The guard above finds what it exists to find, and passes over prose.
#[test]
fn the_unsent_pid_guard_reads_code_only() {
    let emitting = "fn out() -> u32 { let pid = 13_026; pid }";
    assert!(names_pid(&without_test_items(&code_only(emitting)), 13026));
    assert!(names_pid("pid: Some(13026),", 13026));
    assert!(!names_pid("213026 130260 13_0260", 13026));
    let prose = r#"
        // 13026 belongs to the EEG-Überführungszeitreihen family.
        const WHY: &str = "13026 is not routed";
        #[cfg(test)]
        mod tests {
            fn not_claimed() { assert!(!claimed().contains(&13_026)); }
        }
        #[cfg(test)]
        fn fixture() -> u32 { 13026 }
        #[cfg(test)]
        mod elsewhere;
        fn after() {}
    "#;
    let code = without_test_items(&code_only(prose));
    assert!(!names_pid(&code, 13026), "{code}");
    assert!(code.contains("fn after()"), "{code}");

    let mut unnamed = std::collections::BTreeSet::from([13_026, 13_028]);
    strike_named(&mut unnamed, &code);
    assert_eq!(unnamed.len(), 2, "prose and test items name nothing");
    strike_named(&mut unnamed, &without_test_items(&code_only(emitting)));
    assert_eq!(unnamed.into_iter().collect::<Vec<_>>(), [13_028]);
}

/// Every `.rs` file under `dir`, recursively. A directory that cannot be
/// read is a failure, not an empty answer.
fn rust_sources(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{} cannot be read: {e}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|e| panic!("an entry of {} cannot be read: {e}", dir.display()))
            .path();
        if path.is_dir() {
            rust_sources(&path, files);
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
}

/// `code` ([`code_only`] text) with every item under `#[cfg(test)]` blanked:
/// through its closing brace, or to the `;` of a bodiless one.
fn without_test_items(code: &str) -> String {
    const ATTRIBUTE: &str = "#[cfg(test)]";
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(at) = rest.find(ATTRIBUTE) {
        out.push_str(&rest[..at]);
        let item = &rest[at..];
        let end = match item.find(['{', ';']) {
            Some(open) if item[open..].starts_with('{') => {
                let mut depth = 0usize;
                item[open..]
                    .char_indices()
                    .find_map(|(offset, c)| {
                        match c {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        (depth == 0).then_some(open + offset + 1)
                    })
                    .unwrap_or(item.len())
            }
            Some(semicolon) => semicolon + 1,
            None => item.len(),
        };
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

/// Whether `code` holds `pid` as a number of its own, plain or grouped
/// (`13026`, `13_026`).
fn names_pid(code: &str, pid: u32) -> bool {
    let digits = pid.to_string();
    let grouped = format!("{}_{}", &digits[..2], &digits[2..]);
    [digits, grouped].iter().any(|needle| {
        code.match_indices(needle.as_str()).any(|(at, _)| {
            let digit = |c: char| c.is_ascii_digit();
            !code[..at].ends_with(digit) && !code[at + needle.len()..].starts_with(digit)
        })
    })
}

/// Whether a string literal of `code` holds the wire's own `RFF+Z13:<pid>`.
/// `code` is [`code_only`] text and `uncommented` the same range with its
/// literals kept, so a match that `code` shows blank lies inside a literal.
fn names_rff_z13(code: &str, uncommented: &str, pid: u32) -> bool {
    let needle = format!("RFF+Z13:{pid}");
    uncommented.match_indices(&needle).any(|(at, _)| {
        let end = at + needle.len();
        code.as_bytes()[at..end].iter().all(|b| *b == b' ')
            && !uncommented[end..].starts_with(|c: char| c.is_ascii_digit())
    })
}

/// The WiM MSB-Wechsel of both Sparten passes its profile in every direction:
/// each of the four Anfragen (BK6-24-174 Anlage 2a Kap. 2.2–2.4, AWH WiM Gas
/// 2.0) under every Transaktionsgrund its column publishes, and each answer
/// under every code its Entscheidungsbaum publishes.
#[test]
fn every_msb_wechsel_message_passes_its_profile() {
    let mut failures = Vec::new();
    for start in STARTS {
        let fv = started_on(start);
        for (expected, was, pending) in msb_wechsel(start == STARTS[1]) {
            assert_eq!(pending.payload["pid"], expected, "{was}");
            let (_, found) = findings_with(
                &pending,
                &fv,
                &msb_wechsel_partei(
                    expected,
                    pending.payload["sender"].as_str().expect("a sender"),
                ),
            );
            if !found.is_empty() {
                failures.push(format!(
                    "{expected} {was} under {fv}:\n  {}",
                    found.join("\n  ")
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} MSB-Wechsel messages short of their profile:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The Transaktionsgründe the workflow admits are exactly those the column of
/// the Anfrage and of each answer publishes: one too many is refused by the
/// profile, and one missing refuses a valid inbound Anfrage.
#[test]
fn the_msb_wechsel_reasons_are_the_columns_reasons() {
    use mako_wim::geraetewechsel::{DEVICE_CHANGE_PIDS, antwort_pid_for, transaktionsgruende};
    use std::collections::BTreeSet;
    let mut checked = 0;
    for profile in edi_energy::registry::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
    {
        for &anfrage in DEVICE_CHANGE_PIDS {
            for column in [
                Some(anfrage),
                antwort_pid_for(anfrage, true),
                antwort_pid_for(anfrage, false),
            ]
            .into_iter()
            .flatten()
            {
                let Some(af) = profile.anwendungsfall(column) else {
                    continue;
                };
                // The Grund is the place's first DE 9013; the Ergänzung of a
                // 55052 is its second.
                let published: BTreeSet<&str> = profile
                    .structure
                    .layouts
                    .iter()
                    .filter(|l| {
                        l.tag == "STS"
                            && l.leaves()
                                .next()
                                .is_some_and(|(_, _, e)| e.codes.iter().any(|c| c.code == "7"))
                    })
                    .filter_map(|l| af.element_rules(&l.nr).find(|r| r.de == "9013"))
                    .flat_map(|r| r.operands.iter().filter_map(|o| o.code.as_deref()))
                    .collect();
                assert_eq!(
                    transaktionsgruende(column)
                        .iter()
                        .copied()
                        .collect::<BTreeSet<_>>(),
                    published,
                    "{column}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 2 * 24, "only {checked} columns were compared");
}

/// The Netzbetreiber and the two Messstellenbetreiber of an MSB-Wechsel in the
/// Sparte of `code`: `(nb, msbn, msba)`.
fn msb_wechsel_mp_ids(code: u32) -> (&'static str, &'static str, &'static str) {
    if code < 50_000 {
        (GNB_GAS, "9800357000004", "9800012345678")
    } else {
        (NB, "9900012345678", "9900012345685")
    }
}

/// The registry of the party that sends as `mp_id`. One registry refuses two
/// MP-IDs in one role, so the two Messstellenbetreiber never share one.
fn msb_wechsel_partei(code: u32, mp_id: &str) -> makod::party_registry::MpIdRegistry {
    let (nb, ..) = msb_wechsel_mp_ids(code);
    let role = match (code < 50_000, mp_id == nb) {
        (true, true) => "GNB",
        (true, false) => "GMSB",
        (false, true) => "NB",
        (false, false) => "MSB",
    };
    makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
        mp_id: mp_id.to_owned(),
        roles: vec![role.to_owned()],
        primary: true,
        agency: None,
        as4: None,
    }])
    .expect("registry")
}

/// The record each MSB-Wechsel message that carries one states, from the
/// message corpus: the editions list different record columns, so `s22` picks
/// the UTILMD Strom 2.2 one.
fn msb_wechsel_stammdaten(
    code: u32,
    grund: &str,
    s22: bool,
) -> Option<mako_engine::payload::Stammdaten> {
    macro_rules! corpus {
        ($file:literal) => {
            include_str!(concat!(
                "../../../../crates/edi-energy/tests/fixtures/utilmd/valid/",
                $file
            ))
        };
    }
    let wire = match (code, s22) {
        (55_039, _) => corpus!("beispiel_55039_kuendigung_msb.edi"),
        (55_040, _) => corpus!("beispiel_55040_bestaetigung_kuendigung_msb.edi"),
        (55_042, _) => corpus!("beispiel_55042_anmeldung_msb.edi"),
        (55_043, false) => corpus!("beispiel_55043_bestaetigung_anmeldung_msb.edi"),
        (55_168, true) => corpus!("gmsb_verpflichtungsanfrage_s22.edi"),
        (55_168, false) => corpus!("beispiel_55168_verpflichtungsanfrage.edi"),
        (55_043 | 55_169, true) => corpus!("gmsb_selbstuebernahme_s22.edi"),
        (55_169, false) => corpus!("beispiel_55169_bestaetigung_verpflichtungsanfrage.edi"),
        (44_039, _) => corpus!("beispiel_44039_kuendigung_msb_gas.edi"),
        (44_040, _) => corpus!("beispiel_44040_bestaetigung_kuendigung_msb_gas.edi"),
        (44_042, _) => corpus!("beispiel_44042_anmeldung_msb_gas.edi"),
        (44_043, _) => corpus!("beispiel_44043_bestaetigung_anmeldung_msb_gas.edi"),
        (44_168, _) => corpus!("gmsb_verpflichtungsanfrage_g12.edi"),
        (44_169, _) => corpus!("gmsb_selbstuebernahme_g12.edi"),
        _ => return None,
    };
    // The record names as MSB the one the Vorgang assigns.
    let (_, msbn, _) = msb_wechsel_mp_ids(code);
    let wire = match (code / 1000, code % 1000) {
        (55, 43 | 168 | 169) => wire
            .replace("9900357000004", msbn)
            .replace("4012345000023", msbn),
        (44, 43 | 168 | 169) => wire.replace("9807317000007", msbn),
        _ => wire.to_owned(),
    };
    let mut record = crate::stammdaten_fixture::stammdaten_fuer(&wire, MELO);
    // A Gas order naming its Messlokation names no Gerät beside it (UTILMD AHB
    // Gas 1.2 Kap. 6.1, `[138]`), and a Neuanlage has none yet (`[78]`): no
    // Zähleinrichtung, no reference to one and in Strom no Turnusablesung.
    let neuanlage = matches!(code, 55_168 | 44_168) && grund == "E02";
    if neuanlage || matches!(code, 44_039 | 44_042) {
        record.bloecke.retain(|b| b.seq != "Z03");
    }
    if neuanlage {
        let starts = |s: &mako_engine::payload::StammdatenSegment, tag: &str, codes: &[&str]| {
            s.tag == tag
                && s.elemente
                    .first()
                    .and_then(|e| e.first())
                    .is_some_and(|c| codes.contains(&c.as_str()))
        };
        if code == 55_168 {
            record.sg6.retain(|s| !starts(s, "DTM", &["752"]));
        }
        for block in &mut record.bloecke {
            if code == 44_168 && block.seq == "Z20" {
                block
                    .segmente
                    .retain(|s| !starts(s, "RFF", &["MG", "Z11", "Z19"]));
            }
        }
    }
    Some(record)
}

/// Every MSB-Wechsel message mako's workflow writes: its PID, what it is, and
/// the outbox entry.
fn msb_wechsel(s22: bool) -> Vec<(u32, String, PendingOutbox)> {
    use mako_pruefung::codes::{Cluster, codes_im_cluster};
    use mako_wim::geraetewechsel::{
        Auftragsangaben, DEVICE_CHANGE_PIDS, Vertragsbindung, antwort_pid_for, transaktionsgruende,
        wim_ebd,
    };
    use mako_wim::{DeviceChangeCommand as C, WimDeviceChangeWorkflow as W};
    let mut cases = Vec::new();
    for &anfrage in DEVICE_CHANGE_PIDS {
        let (nb, msbn, msba) = msb_wechsel_mp_ids(anfrage);
        // Kündigung MSBN → MSBA · Beginn MSBN → NB · Ende MSBA → NB ·
        // Verpflichtungsanfrage NB → gMSB.
        let (von, an) = match anfrage % 1000 {
            39 => (msbn, msba),
            42 => (msbn, nb),
            51 => (msba, nb),
            _ => (nb, msbn),
        };
        for &grund in transaktionsgruende(anfrage) {
            for naechstmoeglich in [false, true] {
                if naechstmoeglich && !matches!(anfrage, 55_039 | 44_039) {
                    continue;
                }
                let out = W::handle(
                    &Default::default(),
                    C::InitiateDeviceChange {
                        pid: pid(anfrage),
                        sender: MarktpartnerCode::new(von),
                        receiver: MarktpartnerCode::new(an),
                        melo_id: MeLo::new(MELO),
                        process_date: "20270201".into(),
                        message_ref: MessageRef::new("WIMVG1"),
                        angaben: Auftragsangaben {
                            transaktionsgrund: Some(grund.into()),
                            naechstmoeglich,
                            beauftragung: matches!(anfrage, 55_042 | 44_042),
                            stammdaten: msb_wechsel_stammdaten(anfrage, grund, s22)
                                .unwrap_or_default(),
                        },
                    },
                )
                .expect("the Anfrage is sent");
                let was = format!("Anfrage {grund}, nächstmöglich: {naechstmoeglich}");
                cases.push((anfrage, was, the_utilmd(out.outbox)));
            }
        }
        let ebd = wim_ebd(anfrage).expect("an Entscheidungsbaum");
        for (cluster, bestaetigt) in [(Cluster::Zustimmung, true), (Cluster::Ablehnung, false)] {
            let expected = antwort_pid_for(anfrage, bestaetigt).expect("an answer PID");
            for code in codes_im_cluster(ebd, cluster) {
                // The gMSB commits to the Netzbetreiber's own date (WiM Teil 1
                // Kap. 2.4.2 Nr. 4), so its workflow sends no Terminänderung.
                if matches!(expected, 55_169 | 44_169) && code.code == "Z01" {
                    continue;
                }
                // E_0202 / E_2005 publish E17 for an Aufhebung alone.
                let grund = match (anfrage % 1000, code.code) {
                    (51, "E17") => "ZG9",
                    _ => transaktionsgruende(anfrage)[0],
                };
                let received = W::handle(
                    &Default::default(),
                    C::ReceiveUtilmd {
                        naechstmoeglich: false,
                        beauftragung: false,

                        document_number: "BGM-TEST-1".to_owned(),
                        pid: pid(anfrage),
                        sender: MarktpartnerCode::new(von),
                        receiver: MarktpartnerCode::new(an),
                        melo_id: MeLo::new(MELO),
                        device_id: mako_engine::types::DeviceId::new("ZAEHLER1"),
                        document_date: "20261201".into(),
                        message_ref: MessageRef::new("WIM1"),
                        vorgangsnummer: Some("WIMVG1".into()),
                        process_date: Some("20270201".into()),
                        transaktionsgrund: Some(grund.into()),
                        validation_passed: true,
                        validation_errors: vec![],
                        received_at: time::OffsetDateTime::now_utc(),
                    },
                )
                .expect("the Anfrage is received");
                let state = fold::<W>(Default::default(), &received.events);
                let out = W::handle(
                    &state,
                    C::DispatchAntwort {
                        messlokation: None,
                        bestaetigt,
                        antwort_code: code.code.into(),
                        bemerkung: None,
                        abweichender_termin: matches!(code.code, "Z01" | "Z12" | "Z14")
                            .then(|| "20270301".into()),
                        closure_includes_malo: None,
                        vertragsbindung: (code.code == "Z12").then(|| Vertragsbindung {
                            frist: "01MT".to_owned().try_into().expect("ZZRB"),
                            termin: Some("0501".to_owned().try_into().expect("MMDD")),
                        }),
                        stammdaten: msb_wechsel_stammdaten(expected, grund, s22),
                    },
                )
                .unwrap_or_else(|e| panic!("{expected} {}: {e}", code.code));
                cases.push((
                    expected,
                    format!("{} „{}“", code.code, code.bedeutung),
                    the_utilmd(out.outbox),
                ));
            }
        }
    }
    cases
}

/// Every test [`EIGENE_TESTS`] names exists in the file it names and holds a
/// message to the pre-send gate in code that names the PID
/// ([`gates_sendability`]) — so a renamed or deleted test, one that only
/// renders, or one that gates another PID's message cannot keep a PID
/// covered.
#[test]
fn every_named_test_exists_and_names_its_pid() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut missing = Vec::new();
    for (pid, path, test) in EIGENE_TESTS {
        let source = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        if let Err(why) = gates_sendability(&source, test, *pid) {
            missing.push(format!("{pid} {path}::{test}: {why}"));
        }
    }
    assert!(
        missing.is_empty(),
        "named tests that do not prove their PID: {missing:#?}"
    );
}

/// The calls that put the pre-send gate's question to a message — an AHB
/// column applied and no finding that bars sending:
///
/// - `is_sendable`, `sending_refusals` — `edi_energy::ValidationReport`, the
///   check `transport::as4_sender` runs, and makod's test helper of the
///   second name over a rendered wire;
/// - `bars_sending` — the predicate both are built on;
/// - `assert_sendable` — `edifact_renderer`'s assertion over a rendered wire;
/// - `utilmd_ahb_findings` — renders a pending UTILMD in its process's
///   release and returns what the gate refuses;
/// - `gate_verdict` — the door's own gate over an outbox;
/// - `Urteil::Besteht` — a rehearsal's verdict, which is `inspect_gate`'s.
///
/// A helper that wraps one of them (`sendable_wire`, `render_ahb_valid`) is
/// found through its body, not listed.
const GATE_CALLS: &[&str] = &[
    "is_sendable",
    "sending_refusals",
    "bars_sending",
    "assert_sendable",
    "utilmd_ahb_findings",
    "gate_verdict",
    "Urteil::Besteht",
];

/// Whether the test `test` of `source` holds a message of `pid` to the
/// pre-send gate. Its call closure — its body and the body of every function
/// of the same file it reaches through calls — must contain one of
/// [`GATE_CALLS`] and name `pid`; a PID named only by a function outside the
/// closure belongs to another test. A gate call counts as code only. The PID
/// counts as a number in code ([`names_pid`]) or as the wire's own
/// `RFF+Z13:<pid>` inside a string literal ([`names_rff_z13`]), which is how
/// a test states which message it holds. Its digits elsewhere in a literal —
/// an assertion's message, a refusal's text — and in a comment name nothing.
fn gates_sendability(source: &str, test: &str, pid: u32) -> Result<(), String> {
    let code = code_only(source);
    let uncommented = blanked(source, false);
    let mut open = fn_bodies(&code, test);
    if open.is_empty() {
        return Err(format!("no `fn {test}` in the file"));
    }
    let mut seen = std::collections::BTreeSet::from([test.to_owned()]);
    let (mut gated, mut named) = (false, false);
    while let Some(body) = open.pop() {
        gated |= GATE_CALLS.iter().any(|call| body.contains(call));
        // Blanking is byte for byte, so the body's range in `code` is its
        // range in the text that keeps the literals.
        let at = body.as_ptr() as usize - code.as_ptr() as usize;
        named |=
            names_pid(body, pid) || names_rff_z13(body, &uncommented[at..at + body.len()], pid);
        for callee in called(body) {
            if seen.insert(callee.to_owned()) {
                open.extend(fn_bodies(&code, callee));
            }
        }
    }
    if !gated {
        return Err(format!(
            "neither the test nor a function of its file it calls holds a message to the \
             pre-send gate — one of {GATE_CALLS:?}"
        ));
    }
    if !named {
        return Err(format!(
            "neither the test nor a function of its file it calls names {pid}"
        ));
    }
    Ok(())
}

/// `source` with every comment, string and character literal blanked, byte
/// for byte, so a brace or a name inside one is not read as code.
fn code_only(source: &str) -> String {
    blanked(source, true)
}

/// `source` with every comment blanked byte for byte, and with `literals`
/// every string and character literal too. A literal is always read as one, so
/// a `//` inside it is not taken for a comment.
fn blanked(source: &str, literals: bool) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut out[from..to.min(bytes.len())] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        let end = if rest.starts_with(b"//") {
            i + rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            let mut depth = 0usize;
            let mut j = 0;
            loop {
                if rest[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if rest[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else if j >= rest.len() {
                    break;
                } else {
                    j += 1;
                }
            }
            i + j
        } else if rest[0] == b'r' && (i == 0 || !ident(bytes[i - 1])) && {
            let hashes = rest[1..].iter().take_while(|b| **b == b'#').count();
            rest.get(1 + hashes) == Some(&b'"')
        } {
            let hashes = rest[1..].iter().take_while(|b| **b == b'#').count();
            let close: Vec<u8> = std::iter::once(b'"')
                .chain(std::iter::repeat_n(b'#', hashes))
                .collect();
            let start = 2 + hashes;
            let len = rest[start..]
                .windows(close.len())
                .position(|w| w == close)
                .map_or(rest.len(), |p| start + p + close.len());
            i + len
        } else if rest[0] == b'"' {
            let mut j = 1;
            while j < rest.len() && rest[j] != b'"' {
                j += if rest[j] == b'\\' { 2 } else { 1 };
            }
            i + j + 1
        } else if rest[0] == b'\'' {
            // A character literal closes after one character or one escape;
            // anything else is a lifetime.
            let width = match rest.get(1) {
                // The escaped character is skipped before the closing quote
                // is searched: in `'\''` it is a quote itself.
                Some(b'\\') => rest
                    .get(3..)
                    .and_then(|tail| tail.iter().position(|b| *b == b'\''))
                    .map(|p| p + 4),
                Some(first) => {
                    let len = match first {
                        0xF0.. => 4,
                        0xE0.. => 3,
                        0xC0.. => 2,
                        _ => 1,
                    };
                    (rest.get(1 + len) == Some(&b'\'')).then_some(len + 2)
                }
                None => None,
            };
            match width {
                Some(width) => i + width,
                None => {
                    i += 1;
                    continue;
                }
            }
        } else {
            i += 1;
            continue;
        };
        if literals || rest.starts_with(b"//") || rest.starts_with(b"/*") {
            blank(&mut out, i, end);
        }
        i = end;
    }
    String::from_utf8(out).expect("blanking whole literals keeps the text UTF-8")
}

/// The body of every `fn name` in `code` ([`code_only`] text), braces included.
fn fn_bodies<'a>(code: &'a str, name: &str) -> Vec<&'a str> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut bodies = Vec::new();
    for (at, _) in code.match_indices(name) {
        let before = code[..at].trim_end();
        let after = &code[at + name.len()..];
        if code[..at].ends_with(ident)
            || !before.ends_with("fn")
            || before[..before.len() - 2].ends_with(ident)
            || !after.starts_with(['(', '<'])
        {
            continue;
        }
        // The first brace after the signature opens the body; a `;` before it
        // is a declaration without one.
        let Some(open) = after
            .find(['{', ';'])
            .filter(|p| after[*p..].starts_with('{'))
        else {
            continue;
        };
        let mut depth = 0usize;
        for (offset, c) in after[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        bodies.push(&after[open..=open + offset]);
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    bodies
}

/// Every name `body` calls or passes on: an identifier followed by `(` or a
/// turbofish, and one standing alone as an argument (`.map(helper)`).
fn called(body: &str) -> Vec<&str> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut names = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find(|c: char| c.is_ascii_alphabetic() || c == '_') {
        let word = &rest[start..];
        let len = word.find(|c| !ident(c)).unwrap_or(word.len());
        let after = word[len..].trim_start();
        let before = rest[..start].trim_end();
        if after.starts_with('(')
            || after.starts_with("::<")
            || (before.ends_with(['(', ',']) && after.starts_with([')', ',']))
        {
            names.push(&word[..len]);
        }
        rest = &word[len..];
    }
    names
}

/// The guard refuses what it exists to refuse: a test that only renders, and
/// a name with no function behind it — and accepts a gate reached through a
/// helper of the same file, however the call is spelled.
#[test]
fn the_named_test_guard_requires_a_gate() {
    const RENDER_ONLY: &str = r#"
        // assert_sendable(&wire) is what this test lacks.
        #[test]
        fn renders() {
            let wire = render_to_wire_bytes(&message());
            assert!(wire.contains("is_sendable"), "{wire}");
        }
        fn message() -> Message { Message { pid: 17115 } }
        fn elsewhere() { assert_sendable("UNA"); }
    "#;
    let refused = gates_sendability(RENDER_ONLY, "renders", 17115).unwrap_err();
    assert!(refused.contains("pre-send gate"), "{refused}");

    const THROUGH_A_HELPER: &str = r#"
        #[tokio::test]
        async fn renders<'a>() {
            let brace = '{';
            let quotes = ['\'','{'];
            let wires: Vec<_> = messages().iter().map(wire_of).collect();
        }
        fn wire_of(message: &Message) -> String {
            // 17117 is rendered by another test.
            assert_eq!(message.pid, 17_116, "RFF+Z13:17118 // 17119");
            assert!(!wire.contains("RFF+Z13:171200"), "17121 is not rendered");
            let wire = render(message);
            checked::<Strom>(&wire);
            wire
        }
        fn checked<S>(wire: &str)
        where
            S: Sparte,
        {
            let report = validate(wire);
            assert!(report.is_sendable(), "{report:?}");
        }
    "#;
    // Named as a number in code, and as the wire's `RFF+Z13:<pid>` in a
    // literal.
    assert_eq!(
        gates_sendability(THROUGH_A_HELPER, "renders", 17116),
        Ok(())
    );
    assert_eq!(
        gates_sendability(THROUGH_A_HELPER, "renders", 17118),
        Ok(())
    );
    // Not named: bare digits in a literal, a longer number after `RFF+Z13:`,
    // an assertion's message, and a comment.
    for unnamed in [17119, 17120, 17121, 17117] {
        let refused = gates_sendability(THROUGH_A_HELPER, "renders", unnamed).unwrap_err();
        assert!(refused.contains(&format!("names {unnamed}")), "{refused}");
    }
    assert_eq!(code_only("['\\'','{']"), "[    ,   ]");

    // The gate is in the closure and the PID only in a function the test
    // does not reach: the test gates another PID's message.
    const ANOTHER_PID: &str = r#"
        fn renders() { assert_sendable(&wire(pid(55_001))); }
        fn pid(code: u32) -> Pruefidentifikator { Pruefidentifikator::new(code) }
        fn unreached() -> PendingOutbox { anmeldung(55002) }
    "#;
    assert_eq!(gates_sendability(ANOTHER_PID, "renders", 55001), Ok(()));
    let unnamed = gates_sendability(ANOTHER_PID, "renders", 55002).unwrap_err();
    assert!(unnamed.contains("names 55002"), "{unnamed}");

    const IN_THE_BODY: &str = "fn renders() { assert_sendable(&wire(17115)); }";
    assert_eq!(gates_sendability(IN_THE_BODY, "renders", 17115), Ok(()));

    let absent = gates_sendability(IN_THE_BODY, "render", 17115).unwrap_err();
    assert!(absent.contains("no `fn render`"), "{absent}");
    let declared = gates_sendability("trait T { fn renders(); }", "renders", 17115).unwrap_err();
    assert!(declared.contains("no `fn renders`"), "{declared}");
}

/// A 55052 answering a process started on 15.09.2026 goes out in that
/// process's release — the UTILMD Strom release in force on its format
/// version's Anwendungszeitpunkt, fv20251001 — and passes that profile; it is
/// not rendered in the fv20261001 release in force on the day it is sent.
#[test]
fn an_answer_is_validated_against_the_release_of_its_process() {
    let fv = started_on(time::macros::date!(2026 - 09 - 15));
    let (release, found) = findings(&bestaetigung_ende_msb(), &fv);
    let fv20251001 = edi_energy::registry::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .find(|p| {
            p.message_type() == edi_energy::MessageType::Utilmd
                && p.release().track() == edi_energy::ReleaseTrack::Strom
                && p.valid_from() == Some(time::macros::date!(2025 - 10 - 01))
        })
        .expect("the fv20251001 UTILMD Strom profile")
        .release()
        .clone();
    assert_eq!(release, fv20251001, "{fv}");
    assert!(found.is_empty(), "55052 under {fv}: {found:#?}");
}

/// The Gas Bestätigung EoG, rendered from marktd's record and the LF's own
/// facts, passes its profile.
#[tokio::test]
async fn the_gas_bestaetigung_eog_passes_its_profile() {
    let om = crate::e2e_gnb_lf_combined_gas::rendered_44014().await;
    let pending = PendingOutbox::new(&*om.message_type, &*om.recipient, om.payload.clone());
    assert_eq!(pending.payload["pid"], 44014);
    let (_, found) = findings(&pending, &started_on(mako_fristen::heute()));
    assert!(found.is_empty(), "44014: {found:#?}");
}

/// The process edition controls whether the 55013 carries the metering classification
/// (UTILMD AHB Strom 2.2, ch. 8.6, p. 136).
#[tokio::test]
async fn the_strom_anmeldung_eog_goes_out_in_the_release_of_its_day() {
    for day in STARTS {
        let msg = crate::e2e_nb_lf_combined_strom::rendered_55013(day).await;
        assert_eq!(msg.format_version.as_ref(), Some(&started_on(day)));
        let rendered = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry()).unwrap();
        let wire = String::from_utf8(rendered.bytes).unwrap();
        assert_eq!(wire.contains("CCI+++Z83'"), day == STARTS[1], "{wire}");
        use edi_energy::EdiEnergyMessage as _;
        let report = edi_energy::parse(wire.as_bytes())
            .unwrap()
            .validate_on_date(day)
            .unwrap();
        let refusals: Vec<_> = report.sending_refusals().collect();
        assert!(refusals.is_empty(), "{day}: {refusals:?}");
    }
}

/// The Strom Bestätigung EoG, rendered from marktd's record and the
/// Versorgungsart the E/G states, passes its profile.
#[tokio::test]
async fn the_strom_bestaetigung_eog_passes_its_profile() {
    let om = crate::e2e_nb_lf_combined_strom::rendered_55014().await;
    let pending = PendingOutbox::new(&*om.message_type, &*om.recipient, om.payload.clone());
    assert_eq!(pending.payload["pid"], 55014);
    let (_, found) = findings(&pending, &started_on(mako_fristen::heute()));
    assert!(found.is_empty(), "55014: {found:#?}");
    let wire = String::from_utf8(
        makod::edifact_renderer::render_to_wire_bytes(&om, &registry())
            .expect("renders")
            .bytes,
    )
    .expect("UNOC text");
    for place in [
        "STS+7++ZT6+ZW4'",
        "RFF+TN:",
        "SEQ+Z79",
        "SEQ+Z01'CCI+++Z18'CCI+Z36++ZC9'",
        "SEQ+Z75'CCI+Z61++ZF9'CAV+ZU6'",
        "NAD+Z09",
        "NAD+Z04",
    ] {
        assert!(wire.contains(place), "{place} in {wire}");
    }
    assert!(
        !wire.contains("LOC+"),
        "the 55014 names no Lokation: {wire}"
    );
}

/// A multi-code column needs an actual classification; a single-code column supplies its own.
#[test]
fn the_process_edition_decides_the_transaction_reason_supplement() {
    use makod::edifact_renderer::{RenderError, render_to_wire_bytes};

    let parties = registry();
    for start in STARTS {
        let version = started_on(start);
        for (pid, reason, wrong) in [(55013, "ZT6", "ZW4"), (55601, "E02", "ZW1")] {
            let payload = serde_json::json!({"pid": pid, "sender": NB, "receiver": LF,
                "malo": MALO, "process_date": "20261201", "transaktionsgrund": reason});
            let mut message = crate::support::outbox_message("UTILMD", LF, payload);
            message.format_version = Some(version.clone());
            assert!(
                matches!(render_to_wire_bytes(&message, &parties),
                    Err(RenderError::MissingField { field, .. }) if field.contains("transaktionsgrund_ergaenzung")
                ),
                "{pid} {version}"
            );
            message.payload["transaktionsgrund_ergaenzung"] = wrong.into();
            assert!(
                matches!(render_to_wire_bytes(&message, &parties),
                    Err(RenderError::InsufficientPayload { detail, .. }) if detail.contains("transaktionsgrund_ergaenzung")
                ),
                "{pid} {version}"
            );
        }
        for &(pid, build) in SWEEP {
            let pending = build();
            let mut message = crate::support::outbox_message(
                &pending.message_type,
                &pending.recipient,
                pending.payload.clone(),
            );
            message.format_version = Some(version.clone());
            message
                .payload
                .as_object_mut()
                .unwrap()
                .remove("transaktionsgrund_ergaenzung");
            match pid {
                55052 => {
                    let wire = render_to_wire_bytes(&message, &parties).unwrap();
                    assert!(String::from_utf8_lossy(&wire.bytes).contains("STS+7++E03'"));
                    for code in ["ZZB", "ZZC"] {
                        message.payload = end_msb_answer("Z33", Some(code == "ZZB")).payload;
                        message.payload["document_date"] = "20260401".into();
                        let wire = render_to_wire_bytes(&message, &parties).unwrap();
                        assert!(
                            String::from_utf8_lossy(&wire.bytes)
                                .contains(&format!("STS+7++Z33+{code}'"))
                        );
                        assert_eq!(
                            String::from_utf8_lossy(&wire.bytes).contains("DTM+93:"),
                            code == "ZZC"
                        );
                        let supplied = PendingOutbox::new(
                            "UTILMD",
                            pending.recipient.as_ref(),
                            message.payload.clone(),
                        );
                        let (_, refusals) = findings(&supplied, &version);
                        assert!(refusals.is_empty(), "{pid} {version} {code}: {refusals:?}");
                    }
                    if start == STARTS[0] {
                        message.payload["document_date"] = "202603312159".into();
                        assert!(matches!(
                            render_to_wire_bytes(&message, &parties),
                            Err(RenderError::InsufficientPayload { .. })
                        ));
                    }
                }
                // The 55018 lists no Ergänzung; the 55015 and 55017 default
                // to `ZW4`.
                55018 => {
                    let wire = render_to_wire_bytes(&message, &parties).unwrap();
                    assert!(String::from_utf8_lossy(&wire.bytes).contains("STS+7++E03'"));
                }
                55604 | 55605 | 55015 | 55017 => {
                    let wire = render_to_wire_bytes(&message, &parties).unwrap();
                    let expected = if pid == 55605 { "+ZW3'" } else { "+ZW4'" };
                    let text = String::from_utf8_lossy(&wire.bytes);
                    assert!(text.contains(expected), "{pid} {version}");
                    // The note beside `A99` (Kap. 8.6, S. 127, `[48]`) and the
                    // Vorjahresverbrauch of a ZW4 Bestätigung (Kap. 8.1, S. 63,
                    // `[480]`) reach the wire.
                    match pid {
                        55015 => assert!(text.contains("FTX+ACB+++"), "{text}"),
                        55017 => assert!(text.contains("QTY+Z09:3250:KWH'"), "{text}"),
                        _ => {}
                    }
                }
                _ => assert!(
                    matches!(
                        render_to_wire_bytes(&message, &parties),
                        Err(RenderError::MissingField { field, .. }) if field.contains("transaktionsgrund_ergaenzung")
                    ),
                    "{pid} {version}"
                ),
            }
            message.payload["transaktionsgrund_ergaenzung"] = "UNKNOWN".into();
            assert!(
                matches!(render_to_wire_bytes(&message, &parties),
                    Err(RenderError::InsufficientPayload { detail, .. }) if detail.contains("transaktionsgrund_ergaenzung")
                ),
                "{pid} {version}"
            );
        }
    }
}

fn registry() -> makod::party_registry::MpIdRegistry {
    use makod::config::PartyConfig;
    makod::party_registry::MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: NB.to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: LF.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("registry")
}

/// The release `pending` renders in when its process runs under `fv`, and
/// what that release's profile says about it: empty when it passes.
fn findings(pending: &PendingOutbox, fv: &FormatVersion) -> (edi_energy::Release, Vec<String>) {
    findings_with(pending, fv, &registry())
}

/// [`findings`] for a deployment whose parties are `parties`.
fn findings_with(
    pending: &PendingOutbox,
    fv: &FormatVersion,
    parties: &makod::party_registry::MpIdRegistry,
) -> (edi_energy::Release, Vec<String>) {
    use edi_energy::EdiEnergyMessage as _;
    let mut om = crate::support::outbox_message(
        &pending.message_type,
        &pending.recipient,
        pending.payload.clone(),
    );
    om.format_version = Some(fv.clone());
    let wire = match makod::edifact_renderer::render_to_wire_bytes(&om, parties) {
        Ok(w) => w,
        Err(e) => {
            return (
                edi_energy::Release::new("-"),
                vec![format!("does not render: {e:?}")],
            );
        }
    };
    let msg = edi_energy::parse(&wire.bytes).expect("a rendered UTILMD parses");
    let release = msg.detect_release().expect("a release").clone();
    let mut found: Vec<String> = msg
        .validate_on_date(fv.date().expect("an FV<YYYY>-<MM>-<DD>"))
        .expect("the AHB validation runs")
        .sending_refusals()
        .map(|e| e.message.to_string())
        .collect();
    if !found.is_empty() {
        found.push(String::from_utf8_lossy(&wire.bytes).replace('\'', "'\n    "));
    }
    (release, found)
}

fn fold<W: Workflow>(state: W::State, events: &[W::Event]) -> W::State {
    events.iter().fold(state, |s, e| W::apply(s, e))
}

fn pid(code: u32) -> Pruefidentifikator {
    Pruefidentifikator::new(code).expect("a valid PID")
}

/// The one UTILMD an answer writes.
fn the_utilmd(outbox: Vec<PendingOutbox>) -> PendingOutbox {
    let mut utilmd: Vec<_> = outbox
        .into_iter()
        .filter(|p| &*p.message_type == "UTILMD")
        .collect();
    assert_eq!(utilmd.len(), 1, "one UTILMD per answer");
    utilmd.remove(0)
}

/// The LFA's answer to a 55016 the LFN sent to a fixed date, or with
/// `naechstmoeglich` „zum nächstmöglichen Termin" (`DTM+471`).
fn kuendigung(naechstmoeglich: bool, antwort: LfAntwort) -> PendingOutbox {
    kuendigung_beantworten(naechstmoeglich, antwort).expect("the LFA answers")
}

/// [`kuendigung`], or the refusal of an answer that may not go out.
fn kuendigung_beantworten(
    naechstmoeglich: bool,
    antwort: LfAntwort,
) -> Result<PendingOutbox, mako_engine::error::WorkflowError> {
    use mako_gpke::{GpkeKuendigungWorkflow, KuendigungCommand, KuendigungState};
    let vorgang = LfVorgangsdaten {
        vorgangsnummer: Some("VG-KUEND-1".to_owned()),
        transaktionsgrund: Some("E03".to_owned()),
        transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
        naechstmoeglicher_termin: naechstmoeglich.then(|| "20270101".to_owned()),
        ..LfVorgangsdaten::default()
    };
    let out = GpkeKuendigungWorkflow::handle(
        &KuendigungState::New,
        KuendigungCommand::ReceiveKuendigung {
            pid: pid(55016),
            sender: MarktpartnerCode::new(LFN),
            receiver: MarktpartnerCode::new(LF),
            location_id: MaLo::new(MALO),
            document_date: "20261201".to_owned(),
            process_date: "20270101".to_owned(),
            message_ref: MessageRef::new("KUEND-1"),
            vorgang: Box::new(vorgang),
            validation_passed: true,
            validation_errors: vec![],
        },
    )
    .expect("the 55016 is received");
    let state = fold::<GpkeKuendigungWorkflow>(KuendigungState::New, &out.events);
    let out = GpkeKuendigungWorkflow::handle(&state, KuendigungCommand::SendAntwort { antwort })?;
    Ok(the_utilmd(out.outbox))
}

/// The E/G's Ablehnung `A99` of a 55013, with the description `[48]` makes Muss.
fn eog_ablehnung_sonstiges() -> PendingOutbox {
    use mako_gpke::{EogCommand, EogState, GpkeEogWorkflow};
    let out = GpkeEogWorkflow::handle(
        &EogState::New,
        EogCommand::ReceiveAnmeldung {
            pid: pid(55013),
            sender: MarktpartnerCode::new(NB),
            receiver: MarktpartnerCode::new(LF),
            location_id: MaLo::new(MALO),
            document_date: "20261201".to_owned(),
            process_date: "20261201".to_owned(),
            message_ref: MessageRef::new("EOG-1"),
            transaktionsgrund: "ZT7".to_owned(),
            haushaltskunde: Some(true),
            vorgangsnummer: Some("VG-EOG-1".to_owned()),
            kunde_name: None,
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::OffsetDateTime::UNIX_EPOCH,
        },
    )
    .expect("the 55013 is received");
    let state = fold::<GpkeEogWorkflow>(EogState::New, &out.events);
    let out = GpkeEogWorkflow::handle(
        &state,
        EogCommand::SendAntwort {
            accepted: false,
            versorgungsart: None,
            bilanzkreis: None,
            reason: Some("A99".to_owned()),
            bemerkung: Some("Kunde ist nicht eingezogen".to_owned()),
            haushaltskunde: None,
            enfg_grundlage: None,
            enfg_grund: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
        },
    )
    .expect("the E/G refuses");
    the_utilmd(out.outbox)
}

/// `A99` „Sonstiges" out of `ebd`, with the Bemerkung it makes Muss.
fn ablehnung(ebd: &str) -> LfAntwort {
    LfAntwort::ablehnung("A99", ebd).with_bemerkung("Sonstiges")
}

/// The grundzuständige Messstellenbetreiber of the swept Lokationen.
fn msb() -> mako_gpke::ZugeordneterMsb {
    mako_gpke::ZugeordneterMsb::grundzustaendig(NB)
}

/// The NB's answer to an Anmeldung neue Marktlokation 55600 / 55601 — the
/// 55600 a verbrauchende (`ZW4`), the 55601 Geschäftsvorfall 1 (`ZW0`), each
/// offering Produktpaket 1.
fn neuanlage(anfrage: u32, antwort: LfAntwort) -> PendingOutbox {
    let received = GpkeNeuanlageWorkflow::handle(
        &Default::default(),
        NeuanlageCommand::ReceiveAnmeldung {
            pid: pid(anfrage),
            sender: MarktpartnerCode::new(LF),
            receiver: MarktpartnerCode::new(NB),
            location_id: MaLo::new(MALO),
            document_date: "20261001".into(),
            process_date: "20261201".into(),
            message_ref: MessageRef::new("NANLG1"),
            validation_passed: true,
            validation_errors: vec![],
            vorgang: Box::new(LfVorgangsdaten {
                transaktionsgrund: Some("E02".into()),
                transaktionsgrund_ergaenzung: Some(
                    if anfrage == 55601 { "ZW0" } else { "ZW4" }.into(),
                ),
                vorgangsnummer: Some("NANLGVG1".into()),
                ..Default::default()
            }),
            produktpaket_id: Some("1".into()),
        },
    )
    .expect("the Anmeldung is received");
    let state = fold::<GpkeNeuanlageWorkflow>(Default::default(), &received.events);
    let answered = GpkeNeuanlageWorkflow::handle(
        &state,
        NeuanlageCommand::SendAntwort {
            antwort,
            marktlokation: None,
            tranche: None,
        },
    )
    .expect("the answer is accepted");
    the_utilmd(answered.outbox)
}

/// The LFN's answer to an Ankündigung Zuordnung LF 55607.
fn zuordnung_lf(antwort: LfAntwort) -> PendingOutbox {
    let received = GpkeAnkuendigungZuordnungLfWorkflow::handle(
        &Default::default(),
        AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
            pid: pid(55607),
            sender: MarktpartnerCode::new(NB),
            receiver: MarktpartnerCode::new(LF),
            location_id: MaLo::new(MALO),
            document_date: "20261001".into(),
            process_date: "20261201".into(),
            message_ref: MessageRef::new("ZUORD1"),
            fixed_term: None,
            answer_due: None,
            vorgang: Box::new(LfVorgangsdaten {
                transaktionsgrund: Some("E03".into()),
                transaktionsgrund_ergaenzung: Some("ZW8".into()),
                vorgangsnummer: Some("ZUORDVG1".into()),
                ..Default::default()
            }),
            validation_passed: true,
            validation_errors: vec![],
        },
    )
    .expect("the Ankündigung is received");
    let state = fold::<GpkeAnkuendigungZuordnungLfWorkflow>(Default::default(), &received.events);
    let answered = GpkeAnkuendigungZuordnungLfWorkflow::handle(
        &state,
        AnkuendigungZuordnungLfCommand::SendAntwort { antwort },
    )
    .expect("the answer is accepted");
    the_utilmd(answered.outbox)
}

/// The NB's Bestätigung of an Abmeldung Messstellenbetrieb 55051.
fn bestaetigung_ende_msb() -> PendingOutbox {
    end_msb_answer("E03", None)
}

fn end_msb_answer(reason: &str, closure_includes_malo: Option<bool>) -> PendingOutbox {
    use mako_wim::{DeviceChangeCommand, WimDeviceChangeWorkflow};
    let received = WimDeviceChangeWorkflow::handle(
        &Default::default(),
        DeviceChangeCommand::ReceiveUtilmd {
            naechstmoeglich: false,
            beauftragung: false,

            document_number: "BGM-TEST-1".to_owned(),
            pid: pid(55051),
            sender: MarktpartnerCode::new(LF),
            receiver: MarktpartnerCode::new(NB),
            melo_id: MeLo::new(MELO),
            device_id: mako_engine::types::DeviceId::new("ZAEHLER1"),
            document_date: "20261001".into(),
            message_ref: MessageRef::new("WIM1"),
            vorgangsnummer: Some("WIMVG1".into()),
            process_date: Some("20261201".into()),
            transaktionsgrund: Some(reason.into()),
            validation_passed: true,
            validation_errors: vec![],
            received_at: time::OffsetDateTime::now_utc(),
        },
    )
    .expect("the Abmeldung is received");
    let state = fold::<WimDeviceChangeWorkflow>(Default::default(), &received.events);
    let answered = WimDeviceChangeWorkflow::handle(
        &state,
        DeviceChangeCommand::DispatchAntwort {
            messlokation: None,
            bestaetigt: true,
            antwort_code: "E15".into(),
            bemerkung: None,
            closure_includes_malo,
            abweichender_termin: None,
            vertragsbindung: None,
            stammdaten: None,
        },
    )
    .expect("the Bestätigung is accepted");
    the_utilmd(answered.outbox)
}
