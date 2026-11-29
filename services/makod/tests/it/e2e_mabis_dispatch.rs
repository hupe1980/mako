//! The three MaBiS workflows must actually reach their dispatch arms — and
//! reach the *right* one.
//!
//! `e2e_dispatch_coverage_guard` asks one question of every registered PID: was
//! the message silently dropped? That is the widest net in the suite and the
//! thinnest assertion. A PID answers it just as well by spawning a process it
//! had no business spawning, by resuming one that should have spawned, or by
//! being refused for a reason that has nothing to do with the Prüfidentifikator.
//!
//! This file asserts the outcome instead. Every process in these three families
//! has a direction — 55062 spawns, 55064 resumes, 55205 is addressed to a role
//! this deployment does not hold — and the direction is what the domain state
//! machines are built on. A state machine reachable through the wrong door is
//! not the state machine its unit tests describe.
//!
//! The interchanges are hand-built rather than taken from the fixture corpus so
//! each one carries exactly the segments the assertion is about: the `SG10` pair
//! that names a Summenzeitreihe, or the `SG4 STS+E01` pair that carries an
//! Antwortcode and the tree it is drawn from.

use std::sync::Arc;

use mako_engine::{ids::TenantId, registry::ProcessRegistry, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";
const SENDER_MP: &str = "4012345000023";
const LOC: &str = "DE0000000000000000000000000000042";

async fn dispatcher() -> EdifactIngestDispatcher {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    )
}

/// A minimal UTILMD interchange announcing `pid`.
fn utilmd(pid: u32) -> String {
    utilmd_mit_serie(pid, None)
}

/// A UTILMD announcing `pid`, optionally carrying the `SG10` pair that names
/// which Summenzeitreihe it is about.
///
/// 55062 and 55063 are shared by eleven Summenzeitreihen. The Aktivierung
/// 55062 carries `CCI+++ZB4` / `CAV` DE 7111 and `CCI+6`; the Deaktivierung
/// 55063 does not and takes the series of the recorded activation — the
/// adapter refuses either without one rather than guessing (UTILMD AHB Strom
/// 2.2 Kap. 13.1, S. 1100).
fn utilmd_mit_serie(pid: u32, serie: Option<(&str, &str)>) -> String {
    let wire =
        super::support::profile_wire(edi_energy::MessageType::Utilmd, pid, SENDER_MP, OWN_MP);
    match serie {
        Some((code, responsible)) => wire
            .replacen("CAV+Z95'", &format!("CAV+{code}'"), 1)
            .replacen("CCI+6++ZA8'", &format!("CCI+6++{responsible}'"), 1),
        None => wire,
    }
}

/// A minimal ORDERS interchange announcing `pid`.
///
/// `function` is BGM DE1225: `9` = original (Bestellung), `1` = cancellation
/// (Abbestellung). The adapter reads it to decide the Abonnement direction.
fn orders(pid: u32, function: &str) -> String {
    let wire =
        super::support::profile_wire(edi_energy::MessageType::Orders, pid, SENDER_MP, OWN_MP);
    if function == "1" {
        wire.replace(&format!("DOK{pid}'"), &format!("DOK{pid}+1'"))
    } else {
        wire
    }
}

/// Dispatch `edi` as `pid` on `workflow` and return the outcome.
async fn dispatch(edi: &str, workflow: &str, pid: u32) -> IngestOutcome {
    let msg = edi_energy::parse(edi.as_bytes())
        .unwrap_or_else(|e| panic!("test interchange for {pid} does not parse: {e}"));
    dispatcher()
        .await
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .unwrap_or_else(|e| panic!("dispatch of {pid} errored: {e}"))
}

/// The `SG10` pair naming `serie`, for the families that share 55062/55063.
fn cav_fuer(serie: mako_mabis::ZpSerie) -> Option<(&'static str, &'static str)> {
    use mako_mabis::ZpSerie as S;
    Some(match serie {
        S::NetzzeitreiheNachbarNb | S::NetzzeitreiheBiko => ("ZA5", "ZA8"),
        S::LieferantensummenzeitreiheNb => ("ZA1", "ZA8"),
        S::LieferantensummenzeitreiheUenb => ("ZA3", "ZA9"),
        S::Bilanzierungsgebietssummenzeitreihe => ("Z95", "ZA9"),
        S::BilanzkreissummenzeitreiheNb => ("Z97", "ZA8"),
        S::BilanzkreissummenzeitreiheUenb => ("Z99", "ZA9"),
        S::Deltazeitreihenuebertrag => ("ZA4", "ZA9"),
        S::Abrechnungssummenzeitreihe => ("ZA6", "ZB7"),
        S::TaeglicheBgSzr => ("Z96", "ZA9"),
        S::TaeglicheBkSzr => ("ZA0", "ZA9"),
        // These have their own Anfrage PIDs and carry no CAV code.
        S::Zuordnungsermaechtigung
        | S::TaeglicheAauez
        | S::LfAaszr
        | S::MonatlicheAauezBkvLf
        | S::MonatlicheAauezBkvAnfNb
        | S::NetzgangzeitreiheNzr => return None,
    })
}

/// A shared Anfrage code without the SG10 pair is refused, not guessed.
#[tokio::test]
async fn a_shared_anfrage_pid_without_its_series_is_refused() {
    let msg = edi_energy::parse(
        utilmd(55062)
            .replace("CCI+++ZB4'CAV+Z95'", "")
            .replace("UNT+23+", "UNT+21+")
            .as_bytes(),
    )
    .expect("parses");
    let outcome = dispatcher()
        .await
        .dispatch(
            &msg,
            "mabis-zp-lifecycle",
            55062,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        IngestOutcome::Skipped {
            reason: makod::ingest_dispatcher::SKIP_REFUSED_AT_DOOR,
            ..
        }
    ));
}

/// `true` when the dispatcher had no arm for the PID and dropped the message.
fn was_dropped(outcome: &IngestOutcome) -> bool {
    matches!(outcome, IngestOutcome::Skipped { reason, .. } if reason.starts_with("pid_not_in_"))
}

#[tokio::test]
async fn every_zp_lifecycle_anfrage_reaches_its_arm() {
    for familie in mako_mabis::ZP_FAMILIEN {
        // 55063 needs the activation exercised by a_deaktivierung_takes_the_series_of_its_activation.
        if familie.anfrage == 55063 {
            continue;
        }
        // A shared Anfrage code needs the SG10 pair; a code used by exactly one
        // series does not.
        let serie = (mako_mabis::serien_fuer_pid(familie.anfrage).len() > 1)
            .then(|| cav_fuer(familie.serie))
            .flatten();
        let outcome = dispatch(
            &utilmd_mit_serie(familie.anfrage, serie),
            "mabis-zp-lifecycle",
            familie.anfrage,
        )
        .await;
        assert!(
            !was_dropped(&outcome),
            "Anfrage {} was silently dropped — the ingest arm does not cover it",
            familie.anfrage
        );
    }
}

/// A UTILMD Antwort announcing `pid`, carrying `SG4 STS+E01+<code>:<ebd>`.
///
/// Both halves are required: DE 9013 is the Antwortcode and DE 1131 the
/// Entscheidungsbaum it is drawn from, and the same code means opposite things
/// in two trees.
fn utilmd_antwort(pid: u32, code: &str, ebd: &str) -> String {
    let wire = utilmd(pid);
    let sts = wire
        .split('\'')
        .find(|s| s.starts_with("STS+E01++"))
        .expect("answer status");
    wire.replacen(sts, &format!("STS+E01++{code}:{ebd}"), 1)
}

/// Prozessschritt 2 resumes the Anfrage this participant sent.
///
/// „Der NB aktiviert einen MaBiS-ZP … und sendet die entsprechende Information
/// an den BIKO, die vom BIKO nach einer formalen Prüfung (Stammdaten)
/// angenommen oder abgelehnt wird" (BK6-24-174 Anlage 3). The answer is not a
/// new lifecycle, so it must **not** spawn — and it must not be dropped either,
/// which is what it was before the requester side existed.
#[tokio::test]
async fn a_zp_lifecycle_answer_pid_resumes_rather_than_spawning() {
    let zustimmung =
        mako_pruefung::mabis::codes::zustimmung("E_0020").expect("E_0020 publishes a Zustimmung");
    let outcome = dispatch(
        &utilmd_antwort(55064, zustimmung.code, "E_0020"),
        "mabis-zp-lifecycle",
        55064,
    )
    .await;

    assert!(
        !was_dropped(&outcome),
        "an Antwort PID must reach the arm, not be reported as a coverage gap: {outcome:?}"
    );
    assert!(
        !matches!(outcome, IngestOutcome::Spawned { .. }),
        "an answer opens no process of its own: {outcome:?}"
    );
    // No Anfrage was sent in this test, so the resume finds nothing — which is
    // the arm's own decision and exactly what `resume_by_key` reports.
    match outcome {
        IngestOutcome::Skipped { reason, .. } => assert_eq!(reason, "process_not_found"),
        other => panic!("expected the resume to report an orphan answer, got {other:?}"),
    }
}

/// The Weiterleitung of Prozessschritt 4 goes to the **BKV**.
///
/// „Der BIKO leitet nur den nicht abgelehnten MaBiS-ZP an den BKV (des LF)
/// weiter" — a Netzbetreiber is neither the BIKO that forwards nor the BKV that
/// receives, so it stays a coverage-gap skip rather than being given a command
/// it has no role for.
#[tokio::test]
async fn a_zp_lifecycle_weiterleitung_pid_is_reported_as_a_coverage_gap() {
    for pid in [55205_u32, 55208, 55211, 55214] {
        let outcome = dispatch(&utilmd(pid), "mabis-zp-lifecycle", pid).await;
        match outcome {
            IngestOutcome::Skipped { reason, .. } => assert_eq!(
                reason, "pid_not_in_zp_lifecycle_for_this_role",
                "Weiterleitung {pid} is addressed to the BKV"
            ),
            other => panic!("expected a coverage-gap skip for {pid}, got {other:?}"),
        }
    }
}

/// An Antwort whose Entscheidungsbaum this workspace has not catalogued is
/// refused by name rather than read as a refusal.
///
/// The four monatliche-AAÜZ trees resolve, and a code they do not publish is
/// still refused rather than guessed.
///
/// `E_0071`/`E_0078` (Aktivierung, `A13` = Zustimmung) and `E_0072`/`E_0079`
/// (Deaktivierung, `A07` = Zustimmung) differ in exactly one Prüfschritt, so a
/// resolver keyed on the code alone would answer the same for all four. It is
/// keyed on the pair, and `A13` is not a code `E_0072` publishes at all.
#[tokio::test]
async fn the_aauez_answer_trees_resolve_and_an_unpublished_code_does_not() {
    for (pid, code, ebd) in [
        (55_204, "A13", "E_0071"),
        (55_207, "A07", "E_0072"),
        (55_210, "A13", "E_0078"),
        (55_213, "A07", "E_0079"),
    ] {
        let outcome = dispatch(&utilmd_antwort(pid, code, ebd), "mabis-zp-lifecycle", pid).await;
        assert!(
            !was_dropped(&outcome),
            "{ebd} {code} on PID {pid} did not reach its arm"
        );
    }

    // `A13` belongs to the Aktivierung trees; the Deaktivierung pair stops at
    // `A07`. Reading it as a Zustimmung would close a MaBiS-Zählpunkt on a code
    // its own tree never published.
    let msg =
        edi_energy::parse(utilmd_antwort(55_207, "A13", "E_0072").as_bytes()).expect("parses");
    let err = dispatcher()
        .await
        .dispatch(
            &msg,
            "mabis-zp-lifecycle",
            55_207,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect_err("a code the tree does not publish must not be guessed");
    let text = format!("{err}");
    assert!(text.contains("E_0072"), "the error names the tree: {text}");
}

#[tokio::test]
async fn every_anforderung_pid_reaches_its_arm() {
    for &pid in mako_mabis::ANFORDERUNG_PIDS {
        let outcome = dispatch(&orders(pid, "9"), "mabis-anforderung", pid).await;
        assert!(
            !was_dropped(&outcome),
            "Anforderung {pid} was silently dropped — the ingest arm does not cover it"
        );
    }
}

#[tokio::test]
async fn an_abbestellung_reaches_the_arm_and_is_decided_by_the_domain() {
    // BGM function `1` marks a cancellation, and the adapter reads it (verified
    // at the unit level). What this test can assert end-to-end is only that the
    // message reaches its arm.
    //
    // The refusal itself is *not* observable here. `handle` checks AHB
    // validation before the Abonnement rule, and these PIDs have no profile
    // entry, so a hand-built interchange fails MIG validation first and
    // legitimately spawns a `ValidationFailed` process — the Abbestellung branch
    // is never reached. That ordering is correct (an invalid message should not
    // be reasoned about further), which is why the one-shot refusal is pinned by
    // `anforderung::tests::an_inbound_abbestellung_on_a_one_shot_code_is_rejected`
    // against the workflow directly, where validation can be held true.
    //
    // Once 17201–17208 gain AHB profiles this becomes assertable end to end.
    let outcome = dispatch(&orders(17205, "1"), "mabis-anforderung", 17205).await;
    assert!(
        !was_dropped(&outcome),
        "a cancellation must still reach its arm: {outcome:?}"
    );
}

#[tokio::test]
async fn every_listenabgleich_list_reaches_its_arm() {
    for familie in mako_mabis::LISTEN_FAMILIEN {
        let outcome = dispatch(
            &utilmd(familie.liste),
            "mabis-listenabgleich",
            familie.liste,
        )
        .await;
        assert!(
            !was_dropped(&outcome),
            "list {} was silently dropped — the ingest arm does not cover it",
            familie.liste
        );
    }
}

/// The answers to the NB's own lists (55066 / 55202) reach the arm that
/// resumes the list; the answers to the ÜNB's lists (55196 / 55224) are owed
/// to a ÜNB and stay coverage gaps here.
#[tokio::test]
async fn listenabgleich_replies_resume_the_nbs_list_and_the_uenbs_stay_gaps() {
    for familie in mako_mabis::LISTEN_FAMILIEN {
        let outcome = dispatch(
            &utilmd(familie.antwort),
            "mabis-listenabgleich",
            familie.antwort,
        )
        .await;
        let reason = match outcome {
            IngestOutcome::Skipped { reason, .. } => reason,
            other => panic!("{}: no list was sent, got {other:?}", familie.antwort),
        };
        if familie.baeume("NB").is_some() {
            assert!(
                !reason.starts_with("pid_not_in_"),
                "{} answers the NB's list and reaches its arm: {reason}",
                familie.antwort
            );
        } else {
            assert_eq!(
                reason, "pid_not_in_listenabgleich_for_this_role",
                "{} is owed to a ÜNB",
                familie.antwort
            );
        }
    }
}

#[tokio::test]
async fn the_three_workflows_do_not_claim_each_others_pids() {
    // Each workflow must reject a PID belonging to a sibling, rather than
    // accepting it into the wrong state machine.
    let cases = [
        (55062, "mabis-anforderung"),
        (17205, "mabis-zp-lifecycle"),
        (55195, "mabis-zp-lifecycle"),
        (55062, "mabis-listenabgleich"),
    ];
    for (pid, workflow) in cases {
        let edi = if (17000..18000).contains(&pid) {
            orders(pid, "9")
        } else {
            utilmd(pid)
        };
        let outcome = dispatch(&edi, workflow, pid).await;
        assert!(
            !matches!(outcome, IngestOutcome::Spawned { .. }),
            "{workflow} accepted PID {pid}, which belongs to a sibling workflow: {outcome:?}"
        );
    }
}

/// The Deaktivierung 55063 carries no `SG8 SEQ+Z22` / `SG10` (UTILMD AHB
/// Strom 2.2 Kap. 13.1, S. 1100): its series is the one the MaBiS-ZP was
/// activated for. Without a recorded activation it is refused by name.
#[tokio::test]
async fn a_deaktivierung_takes_the_series_of_its_activation() {
    use mako_engine::event_store::CorrelationEntry;
    use mako_engine::process::{Process, RunOptions};
    use mako_engine::types::{BillingPeriod, MarktpartnerCode, MessageRef, Pruefidentifikator};
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    );
    let deaktivierung = edi_energy::parse(utilmd(55063).as_bytes()).expect("parses");
    let ohne = dispatcher
        .dispatch(
            &deaktivierung,
            "mabis-zp-lifecycle",
            55063,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        ohne.as_ref()
            .is_err_and(|e| e.to_string().contains("Aktivierung")),
        "{ohne:?}"
    );

    // The LF holds the NB's 55062 for its LF-SZR (Kategorie A).
    let process = Process::<mako_mabis::MabisZpLifecycleWorkflow, _>::new(
        Arc::new(store.clone()),
        tenant,
        mako_engine::version::WorkflowId::new("mabis-zp-lifecycle", "FV2026-10-01"),
    );
    let korrelation = CorrelationEntry {
        tenant_id: tenant,
        tag: LOC.to_owned(),
        process_id: process.process_id(),
        identity: process.identity(),
    };
    process
        .run(
            mako_mabis::ZpLifecycleCommand::ReceiveAnfrage {
                pid: Pruefidentifikator::const_new(55_062),
                serie: mako_mabis::ZpSerie::LieferantensummenzeitreiheNb,
                vorgang: mako_mabis::ZpVorgang::Aktivierung,
                mabis_zp_id: LOC.to_owned(),
                sender: MarktpartnerCode::new(SENDER_MP),
                receiver: MarktpartnerCode::new(OWN_MP),
                billing_period: BillingPeriod::new("2026-09"),
                document_date: "20260801".to_owned(),
                message_ref: MessageRef::new("AKT-1"),
                validation_passed: true,
                validation_errors: vec![],
            },
            RunOptions::system().correlations(&[korrelation]),
        )
        .await
        .expect("the activation is recorded");

    let outcome = dispatcher
        .dispatch(
            &deaktivierung,
            "mabis-zp-lifecycle",
            55063,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "the Deaktivierung names its series through the activation: {outcome:?}"
    );
}

/// A 55071 reaches the Zuordnungsermächtigung adapter, not the MaBiS-ZP one.
///
/// The message names no Lokation: spawned through the generic Anfrage arm it
/// would be keyed on an empty MaLo and refused as a MaBiS-ZP Anfrage, and the
/// NB would hold no Ermächtigung to check an Anmeldung against (`E_0622`
/// Prüfschritt 60). Its process is keyed on the BKV and its `IDE+24`
/// Vorgangsnummer and records the Zuordnungsermächtigung series.
#[tokio::test]
async fn a_55071_is_received_as_a_zuordnungsermaechtigung() {
    use mako_engine::process::Process;
    use mako_mabis::{MabisZpLifecycleWorkflow, ZpSerie, ZpVorgang};

    let edi = include_str!("../../../../tools/mako-seed/world/utilmd-55071.edi");
    let msg = edi_energy::parse(edi.as_bytes()).expect("the 55071 fixture parses");
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant = TenantId::from_tenant(OWN_MP);
    let dispatcher =
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant);
    let outcome = dispatcher
        .dispatch(
            &msg,
            "mabis-zp-lifecycle",
            55071,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("the 55071 dispatches");
    let IngestOutcome::Spawned { process_id, .. } = outcome else {
        panic!("a 55071 spawns its own process, got {outcome:?}");
    };

    let identity = store
        .as_process_registry()
        .lookup_correlated(tenant, "zuordnungsermaechtigung|9900000000019|ZE0001")
        .await
        .expect("correlation lookup")
        .into_iter()
        .find(|id| id.process_id == process_id)
        .expect("the process is keyed on the BKV and its Vorgangsnummer");
    let state = Process::<MabisZpLifecycleWorkflow, Arc<SlateDbStore>>::from_identity(
        Arc::clone(&store),
        identity,
    )
    .state()
    .await
    .expect("state");
    let data = state.data().expect("the Ermächtigung was recorded");
    assert_eq!(data.serie, ZpSerie::Zuordnungsermaechtigung);
    assert_eq!(data.vorgang, ZpVorgang::Aktivierung);
}
