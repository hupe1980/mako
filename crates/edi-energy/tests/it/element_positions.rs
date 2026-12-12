//! A data element sits at the same position in every message that carries it.
//!
//! Element position is fixed by the UN/EDIFACT directory — it is what a
//! counterparty writes on the wire. The BDEW MIGs list every element of a
//! segment (unused ones as `N`), so the imported layouts carry the directory
//! positions, and the hand-authored layouts in `messages::layouts` — the ones
//! the typed message readers address elements by — must agree with them.
//!
//! A layout that numbers elements by the MIG's list order instead puts
//! REQOTE's `FTX.C108` at position 2 instead of 4 and rejects a correct
//! `FTX+ACB+++Zusaetzliche Informationen`.

// The hand-authored layouts exist only when a message type is enabled.
#![cfg(any_message)]

use edi_energy::ReleaseRegistry;
use edi_energy::messages::layouts;
use edifact::SegmentDefinition;

/// Every hand-authored layout, by tag.
fn hand_authored() -> Vec<(&'static str, &'static SegmentDefinition)> {
    vec![
        ("BGM", &layouts::BGM),
        ("DTM", &layouts::DTM),
        ("NAD", &layouts::NAD),
        ("RFF", &layouts::RFF),
        ("IDE", &layouts::IDE),
        ("LOC", &layouts::LOC),
        ("AJT", &layouts::AJT),
        ("ERC", &layouts::ERC),
        ("FTX", &layouts::FTX),
        ("QTY", &layouts::QTY),
        ("LIN", &layouts::LIN),
        ("PIA", &layouts::PIA),
        ("CCI", &layouts::CCI),
        ("CAV", &layouts::CAV),
        ("SEQ", &layouts::SEQ),
        ("STS", &layouts::STS),
        ("CTA", &layouts::CTA),
        ("COM", &layouts::COM),
    ]
}

#[test]
fn the_hand_authored_layouts_agree_with_every_mig() {
    let mut conflicts = Vec::new();
    let mut checked = 0usize;
    for profile in ReleaseRegistry::global().all_profiles() {
        for (tag, def) in hand_authored() {
            for layout in profile.structure.layouts.iter().filter(|l| l.tag == tag) {
                let origin = format!(
                    "{} {} {tag} (Nr {})",
                    profile.message_type(),
                    profile.release(),
                    layout.nr
                );
                for (ei, el) in layout.elements.iter().enumerate() {
                    let slot = def
                        .elements
                        .iter()
                        .find(|candidate| usize::from(candidate.position()) == ei + 1);
                    let Some(slot) = slot.filter(|slot| slot.data_element() == el.id) else {
                        conflicts.push(format!(
                            "{origin}: expected {} at element {}",
                            el.id,
                            ei + 1
                        ));
                        continue;
                    };
                    checked += 1;
                    let components = slot.components();
                    for (ci, comp) in el.components.iter().enumerate() {
                        let found = components.iter().any(|candidate| {
                            let start = usize::from(candidate.position()) - 1;
                            candidate.data_element() == comp.id
                                && (start..start + usize::from(candidate.repeat_count()))
                                    .contains(&ci)
                        });
                        if !found {
                            conflicts.push(format!(
                                "{origin}: expected {} at {} component {}",
                                comp.id,
                                el.id,
                                ci + 1
                            ));
                        }
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(
        checked > 500,
        "expected the profiles to exercise the layouts, checked {checked}"
    );
    assert!(
        conflicts.is_empty(),
        "a data element sits at one directory position; messages::layouts disagrees with the MIG:\n{}",
        conflicts.join("\n")
    );
}
