//! Guard: which ingest dispatch arms decide whether a process still occupies
//! its business key, and how each of them decides it.
//!
//! A dispatch arm that passes no occupancy verdict resumes any process the
//! correlation index still holds, settled or not — so whether an arm passes one
//! is the difference between a re-sent Anmeldung starting a new process and it
//! being folded into a finished one. The set is small, it grows one workflow at
//! a time as a domain crate publishes `OccupiesBusinessKey` or a terminal-state
//! predicate, and it is stated in prose in two places, which this test holds
//! to the dispatcher — the named workflows and their count.
//!
//! Read off the dispatcher's own source rather than at runtime, because the
//! verdict is a function passed at the call site and leaves no trace on the
//! dispatched process.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How a dispatch arm arrives at its verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    /// The workflow's state implements `OccupiesBusinessKey`.
    Trait,
    /// The state publishes an inherent terminal or occupancy predicate.
    Closure,
    /// The family is keyed on the message's own reference, so any process on
    /// the key is that message (`occupied_by_own_reference`).
    OwnReference,
    /// The arm passes `None` and keeps the presence-based behaviour.
    None,
}

/// Every workflow the dispatcher decides occupancy for, and how.
///
/// Keyed by the workflow type's last path segment, which is what the call site
/// names. `EmobLeg` stands for the `leg!` macro in `emob.rs`, expanded once per
/// Modell-2 leg — `emob-anmeldung`, `emob-zuordnungsende`, `emob-abmeldung`.
const EXPECTED: &[(&str, Verdict, usize)] = &[
    ("AktivierungWorkflow", Verdict::OwnReference, 1),
    ("EmobLeg", Verdict::OwnReference, 3),
    ("GaBiGasAllocationWorkflow", Verdict::Trait, 1),
    ("GaBiGasInvoicWorkflow", Verdict::OwnReference, 1),
    ("GaBiGasMehrMindermengenWorkflow", Verdict::Trait, 1),
    ("GaBiGasMmmaWorkflow", Verdict::OwnReference, 1),
    ("GaBiGasNominationWorkflow", Verdict::OwnReference, 2),
    ("GeliGasDatenabrufWorkflow", Verdict::OwnReference, 1),
    (
        "GeliGasGeschaeftsdatenanfrageWorkflow",
        Verdict::OwnReference,
        1,
    ),
    ("GeliGasMsconsWorkflow", Verdict::OwnReference, 1),
    ("GeliGasPartinWorkflow", Verdict::Trait, 1),
    (
        "GeliGasSperrprozesseInvoicWorkflow",
        Verdict::OwnReference,
        1,
    ),
    ("GeliGasSperrungMsbWorkflow", Verdict::OwnReference, 1),
    (
        "GeliGasStammdatenaenderungWorkflow",
        Verdict::OwnReference,
        1,
    ),
    ("GeliGasStornierungWorkflow", Verdict::Trait, 1),
    ("GeliGasSupplierChangeWorkflow", Verdict::Trait, 1),
    ("GeliGasSupplierChangeWorkflow", Verdict::OwnReference, 2),
    ("GeliGasZuordnungsmeldungWorkflow", Verdict::Trait, 1),
    ("GpkeAbrechnungWorkflow", Verdict::OwnReference, 1),
    ("GpkeAllokationslisteWorkflow", Verdict::OwnReference, 1),
    ("GpkeAnkuendigungZuordnungLfWorkflow", Verdict::Trait, 1),
    ("GpkeBeendigungZuordnungWorkflow", Verdict::OwnReference, 1),
    ("GpkeDatenabrufMsbWorkflow", Verdict::OwnReference, 1),
    ("GpkeEogWorkflow", Verdict::OwnReference, 1),
    (
        "GpkeGeschaeftsdatenanfrageWorkflow",
        Verdict::OwnReference,
        1,
    ),
    (
        "GpkeKonfigurationAenderungWorkflow",
        Verdict::OwnReference,
        1,
    ),
    ("GpkeKuendigungWorkflow", Verdict::Trait, 1),
    ("GpkeLfAbmeldungWorkflow", Verdict::OwnReference, 1),
    ("GpkeMesswerteLieferungWorkflow", Verdict::OwnReference, 5),
    ("GpkeNeuanlageWorkflow", Verdict::Trait, 1),
    ("GpkePartinWorkflow", Verdict::Trait, 1),
    ("GpkeSperrungMsbWorkflow", Verdict::OwnReference, 1),
    ("GpkeStammdatenaenderungWorkflow", Verdict::Closure, 1),
    ("GpkeStammdatenaenderungWorkflow", Verdict::OwnReference, 1),
    ("GpkeStornierungWorkflow", Verdict::OwnReference, 1),
    ("GpkeSupplierChangeWorkflow", Verdict::OwnReference, 1),
    ("GpkeUtiltsWorkflow", Verdict::Trait, 1),
    ("GpkeZuordnungsmeldungWorkflow", Verdict::Trait, 1),
    ("MabisAnforderungWorkflow", Verdict::OwnReference, 1),
    ("MabisBillingWorkflow", Verdict::Trait, 1),
    ("MabisClearinglisteWorkflow", Verdict::OwnReference, 1),
    ("MabisListenabgleichWorkflow", Verdict::OwnReference, 1),
    ("MabisProfilWorkflow", Verdict::OwnReference, 1),
    ("MabisZpLifecycleWorkflow", Verdict::Trait, 1),
    ("MabisZpLifecycleWorkflow", Verdict::OwnReference, 1),
    ("W", Verdict::OwnReference, 1),
    ("SperrungNbWorkflow", Verdict::OwnReference, 1),
    ("WimCommissioningWorkflow", Verdict::OwnReference, 1),
    ("WimDeviceChangeWorkflow", Verdict::OwnReference, 4),
    ("WimErsteinbauWorkflow", Verdict::Closure, 1),
    ("WimGeraeteubernahmeWorkflow", Verdict::Trait, 1),
    ("WimInsrptWorkflow", Verdict::OwnReference, 1),
    ("WimInvoicWorkflow", Verdict::OwnReference, 1),
    ("WimPreisanfrageWorkflow", Verdict::OwnReference, 1),
    ("WimPreislisteWorkflow", Verdict::Trait, 1),
    ("WimRechnungsabwicklungWorkflow", Verdict::OwnReference, 2),
    ("WimTechnikAenderungWorkflow", Verdict::OwnReference, 1),
    ("WimWeiterverpflichtungWorkflow", Verdict::OwnReference, 1),
    ("WimWertebestellungWorkflow", Verdict::OwnReference, 1),
];

fn dispatcher_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/orchestrator/ingest_dispatcher")
}

/// The argument list of every `spawn_or_resume_guarded` / `_keyed` call in the
/// family modules, with the workflow it names.
///
/// Brace-matched rather than line-based: the call spans a dozen lines and its
/// arguments carry parentheses of their own.
fn call_sites() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dispatcher_dir())
        .expect("dispatcher module directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        // `mod.rs` holds the generic helpers the family modules call, so its
        // own `spawn_or_resume` bodies are the definitions, not call sites.
        .filter(|p| p.file_name().is_some_and(|n| n != "mod.rs"))
        .collect();
    files.sort();
    for path in files {
        let src = std::fs::read_to_string(&path).expect("dispatcher source");
        for prefix in ["spawn_or_resume_guarded::<", "spawn_or_resume_keyed::<"] {
            let mut from = 0;
            while let Some(at) = src[from..].find(prefix) {
                let open = from + at + prefix.len();
                let close = open + src[open..].find('>').expect("type argument ends");
                // A workflow generic over its Sparte is named without it.
                let close = close + usize::from(src[close + 1..].starts_with('>'));
                let workflow = src[open..close]
                    .split('<')
                    .next()
                    .expect("a split yields its head")
                    .trim()
                    .rsplit("::")
                    .next()
                    .expect("type path")
                    .to_owned();
                let mut i = close + 2; // past `>(`
                let mut depth = 1usize;
                for ch in src[i..].chars() {
                    i += ch.len_utf8();
                    match ch {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                out.push((workflow, src[close + 2..i].to_owned()));
                from = close;
            }
        }
    }
    out
}

fn observed() -> BTreeMap<(String, Verdict), usize> {
    let mut out = BTreeMap::new();
    for (workflow, args) in call_sites() {
        let verdict = if args.contains("occupies_business_key") {
            Verdict::Trait
        } else if args.contains("is_terminal")
            || args.contains("ist_terminal")
            || args.contains("occupies_announcement_key")
        {
            Verdict::Closure
        } else if args.contains("occupied_by_own_reference") {
            Verdict::OwnReference
        } else {
            Verdict::None
        };
        // The Modell-2 legs share one macro body; name it for what it covers.
        let name = if workflow == "$wf" {
            "EmobLeg".to_owned()
        } else {
            workflow
        };
        *out.entry((name, verdict)).or_default() += 1;
    }
    // The macro call site expands to one workflow per Modell-2 leg.
    if let Some(emob) = out.get_mut(&("EmobLeg".to_owned(), Verdict::OwnReference)) {
        *emob = 3;
    }
    out
}

#[test]
fn every_dispatch_arm_decides_occupancy_the_way_the_docs_say() {
    let observed = observed();
    let expected: BTreeMap<_, _> = EXPECTED
        .iter()
        .map(|(w, v, n)| (((*w).to_owned(), *v), *n))
        .collect();
    assert_eq!(
        observed, expected,
        "the ingest dispatcher's occupancy verdicts moved.\n\
         Update EXPECTED, then the two places that state the set in prose: \
         `Occupancy`'s doc comment in \
         src/orchestrator/ingest_dispatcher/mod.rs and the \
         \"Resuming a settled process\" section of concepts/PROCESS_COVERAGE.md."
    );
}

#[test]
fn the_stated_counts_are_the_counts() {
    let observed = observed();
    let by = |v: Verdict| -> usize {
        observed
            .iter()
            .filter(|((_, kind), _)| *kind == v)
            .map(|(_, n)| n)
            .sum()
    };
    let (trait_impls, closures) = (by(Verdict::Trait), by(Verdict::Closure));
    let total = trait_impls + closures;

    let claim = format!(
        "{total} dispatch arms consult workflow state — {trait_impls} through that trait, {closures} through an inherent state predicate"
    );
    let module = std::fs::read_to_string(dispatcher_dir().join("mod.rs")).expect("mod.rs");
    let flat = module
        .lines()
        .map(|l| l.trim_start_matches("///").trim())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        flat.contains(&claim),
        "`Occupancy`'s doc comment must state `{claim}`"
    );

    // `concepts/` is not in git, so a checkout without it is normal and only
    // costs this half of the guard.
    let concept = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../concepts/PROCESS_COVERAGE.md");
    let Ok(text) = std::fs::read_to_string(&concept) else {
        eprintln!("skipping: {} is not present", concept.display());
        return;
    };
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        format!("**{total}** dispatch arms consult workflow state"),
        format!("{trait_impls} through an `OccupiesBusinessKey`"),
        format!("{closures} through an inherent state predicate"),
    ] {
        assert!(
            flat.contains(&phrase),
            "PROCESS_COVERAGE.md must state `{phrase}`"
        );
    }
}
