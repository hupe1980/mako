//! Integration tests of `edi-energy`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod answer_pid_names;
mod builder_writer_guard;
#[cfg(feature = "utilmd")]
mod candidate;
mod charset;
#[cfg(feature = "utilmd")]
mod condition_advisories;
mod condition_anchoring;
mod conformance;
mod element_positions;
mod extraction_fidelity;
mod fixture_placement;
mod format_boundaries;
mod fuzz_compat;
mod generated_corpus;
mod hierarchy;
mod interchange_party_identity;
mod layout_audit;
mod orders_sperrung_profile;
mod parse;
mod party_agency_code;
#[cfg(all(
    feature = "mscons",
    feature = "reqote",
    feature = "quotes",
    feature = "orders",
    feature = "ordchg",
    feature = "ordrsp"
))]
mod pid_detection;
#[cfg(all(feature = "partin", feature = "utilmd", feature = "ordrsp"))]
mod postal_codes;
#[cfg(feature = "utilmd")]
mod product_values;
mod registry;
mod role_conditions;
mod roundtrip;
mod seed_fixtures;
mod segment_layout_guard;
mod semantic;
mod skeletons;
mod typed_fields;
mod types;
mod validation_snapshot;

#[cfg(any(feature = "mscons", feature = "utilmd"))]
fn count_segments(wire: &str) -> usize {
    edifact::from_bytes(wire.as_bytes())
        .try_fold(0, |count, segment| segment.map(|_| count + 1))
        .expect("fixture contains valid EDIFACT segments")
}
