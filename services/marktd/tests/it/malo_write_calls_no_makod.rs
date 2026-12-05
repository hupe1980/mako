//! Marktd records each MaLo change in its transactional outbox so makod can
//! refresh its cache after an interruption.

const MALO_HANDLER: &str = include_str!("../../src/handlers/malo.rs");
const STATE: &str = include_str!("../../src/state.rs");

/// The fragments a call into makod's admin API needs.
const MAKOD_CALL: &[&str] = &["makod_client", "MakodClient", "/admin/malo"];

#[test]
fn the_malo_handler_makes_no_call_to_makod() {
    for needle in MAKOD_CALL {
        assert!(
            !MALO_HANDLER.contains(needle),
            "services/marktd/src/handlers/malo.rs names {needle:?}: a MaLo write must \
             reach makod through the fan-out, never by a call after its commit"
        );
        assert!(
            !STATE.contains(needle),
            "AppState names {needle:?}: no core handler may call makod"
        );
    }
}

#[test]
fn the_malo_write_enqueues_its_typed_event_in_the_transaction() {
    assert!(
        MALO_HANDLER.contains("crate::events::records::MaloUpdated { version }")
            && MALO_HANDLER.contains("outbox::enqueue(&mut tx, &evt)"),
        "put_malo must enqueue de.mako.markt.malo.updated in its transaction — it is the only \
         way makod's cache learns of the change"
    );
}
