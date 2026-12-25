//! Guard: every registered command refuses a payload key it does not read.
//!
//! serde drops an unknown key silently, so a misspelt `lfa_lieferende` would be
//! a setting that does nothing while the command reports success. A command
//! declares [`Payload::Body`] only when its body type refuses the key itself;
//! this guard holds that claim for every entry, so a new command is covered the
//! day it is registered.

use std::collections::BTreeSet;

use super::registry::COMMAND_REGISTRY;
use super::types::{DispatchError, Payload};

const UNKNOWN: &str = "zz_not_a_payload_key";

#[tokio::test]
async fn every_command_refuses_a_key_it_does_not_read() {
    let state = super::spawn_tests::lf_state().await;
    let mut admitted = Vec::new();
    for desc in COMMAND_REGISTRY {
        let payload = serde_json::json!({ UNKNOWN: true });
        // Through the door itself, so a door that stops checking fails here.
        let refused = match super::handler::dispatch_command_als(&state, desc.name, &payload).await
        {
            Err(e) => format!("{e:?}"),
            Ok(_) => String::new(),
        };
        if !refused.contains(UNKNOWN) {
            admitted.push(format!("{}: {}", desc.name, refused));
        }
    }
    assert!(
        admitted.is_empty(),
        "these commands do not refuse an unknown payload key — give the body \
         type `deny_unknown_fields` or declare `Payload::Keys`:\n{}",
        admitted.join("\n")
    );
}

#[test]
fn a_declared_key_list_names_each_key_once() {
    for desc in COMMAND_REGISTRY {
        if let Payload::Keys(keys) = desc.payload {
            let unique: BTreeSet<_> = keys.iter().collect();
            assert_eq!(unique.len(), keys.len(), "{} repeats a key", desc.name);
        }
    }
}

#[test]
fn the_refusal_names_the_key_and_what_the_command_takes() {
    let keys = Payload::Keys(&["malo_id", "lfa_lieferende"]);
    assert!(
        keys.check(&serde_json::json!({ "malo_id": "51238696012" }))
            .is_ok()
    );
    let Err(DispatchError::InvalidPayload(message)) =
        keys.check(&serde_json::json!({ "malo_id": "51238696012", "lfa_lieferend": "2027-01-01" }))
    else {
        panic!("a misspelt key must be refused");
    };
    assert_eq!(
        message,
        "unknown field `lfa_lieferend`, expected one of `malo_id`, `lfa_lieferende`"
    );
    assert!(
        Payload::Body
            .check(&serde_json::json!({ UNKNOWN: true }))
            .is_ok()
    );
}

/// The fields a closed body type admits, read from serde's own refusal.
fn body_fields<T: serde::de::DeserializeOwned>() -> BTreeSet<String> {
    let message = serde_json::from_value::<T>(serde_json::json!({ UNKNOWN: true }))
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    message
        .split_once("expected one of ")
        .map(|(_, list)| list)
        .unwrap_or_default()
        .split(", ")
        .map(|field| {
            field
                .trim_matches(|c: char| c == '`' || c.is_whitespace())
                .to_owned()
        })
        .filter(|field| !field.is_empty())
        .collect()
}

/// `maloid.lieferbeginn.fortsetzen` strips `tx_id`, fills in the identified
/// `malo_id` and hands the rest to the 55001 body: its keys are that body's
/// fields, `tx_id`, and `nb_mp_id`, which it reads only to refuse an override.
#[test]
fn the_continuation_admits_exactly_the_anmeldung_body() {
    let mut expected = body_fields::<mako_markt::commands::GpkeLieferbeginnAnmelden>();
    assert!(expected.contains("lieferbeginn_datum"), "{expected:?}");
    expected.extend(["tx_id".to_owned(), "nb_mp_id".to_owned()]);
    let desc = COMMAND_REGISTRY
        .iter()
        .find(|d| d.name == "maloid.lieferbeginn.fortsetzen")
        .expect("registered");
    let Payload::Keys(keys) = desc.payload else {
        panic!("the continuation declares its keys");
    };
    let declared: BTreeSet<String> = keys.iter().map(|k| (*k).to_owned()).collect();
    assert_eq!(declared, expected);
}

/// The EoG answer states its code as every answer door does: an Ablehnung
/// names one of `E_0615`'s Ablehnungscodes, and a Bestätigung may name `A09`
/// and nothing else.
#[test]
fn the_eog_answer_reads_its_code_from_antwort_code() {
    use super::gpke::eog_antwortcode;
    let body = |v: serde_json::Value| v;
    assert_eq!(
        eog_antwortcode(&body(serde_json::json!({ "antwort_code": "A05" })), false).ok(),
        Some(Some("A05".to_owned()))
    );
    assert!(eog_antwortcode(&body(serde_json::json!({})), false).is_err());
    assert!(eog_antwortcode(&body(serde_json::json!({ "antwort_code": "A05" })), true).is_err());
    assert_eq!(
        eog_antwortcode(&body(serde_json::json!({ "antwort_code": "A09" })), true).ok(),
        Some(None)
    );
    assert!(
        eog_antwortcode(
            &body(serde_json::json!({ "antwort_code": "A05", "antwort_tree": "E_0622" })),
            false
        )
        .is_err(),
        "a tree other than E_0615 is not this door's"
    );
}

/// The erzeugende form of `STS+Z35` names its Lokation and Objekt together.
#[test]
fn a_restated_answer_names_its_lokation_and_objekt_together() {
    use super::gpke::dritter_antwort;
    let with = |extra: serde_json::Value| {
        let mut body = serde_json::json!({ "dritter_antwortcode": "A39" });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        dritter_antwort(&body, "A57")
    };
    assert!(with(serde_json::json!({})).unwrap().is_some());
    let erzeugend = with(serde_json::json!({
        "dritter_referenz_lokation": "51238696012", "dritter_objekt": "ZW5"
    }))
    .unwrap()
    .unwrap();
    assert_eq!(erzeugend.objekt.as_deref(), Some("ZW5"));
    assert!(with(serde_json::json!({ "dritter_objekt": "ZW5" })).is_err());
    assert!(
        with(serde_json::json!({ "dritter_referenz_lokation": "51238696012", "dritter_objekt": "ZW4" }))
            .is_err()
    );
    assert!(
        dritter_antwort(&serde_json::json!({}), "A05")
            .unwrap()
            .is_none()
    );
}

/// A caller may state the tree, the Codeliste and the Cluster on any answer
/// door; each must agree with what the door resolved.
#[test]
fn an_answer_body_may_not_contradict_the_door() {
    let rahmen = |body: serde_json::Value| super::antwort_rahmen(&body, "E_3001", false);
    assert!(rahmen(serde_json::json!({})).is_ok());
    assert!(rahmen(serde_json::json!({ "antwort_tree": "E_3001", "zustimmung": false })).is_ok());
    assert!(rahmen(serde_json::json!({ "antwort_tree": "E_3020" })).is_err());
    assert!(rahmen(serde_json::json!({ "antwort_codeliste": "E_3020" })).is_err());
    assert!(rahmen(serde_json::json!({ "zustimmung": true })).is_err());
}

/// A Gas `.bestaetigen` carrying an Ablehnungscode is refused, not sent as an
/// Ablehnung — as every Strom answer door already refuses it.
#[test]
fn a_gas_answer_command_names_the_cluster_it_sends() {
    use super::geli_gas::befehl_passt;
    assert!(befehl_passt("E15", "E_3001", true, true).is_ok());
    assert!(befehl_passt("E14", "E_3001", false, false).is_ok());
    assert!(befehl_passt("E14", "E_3001", false, true).is_err());
    assert!(befehl_passt("E15", "E_3001", true, false).is_err());
}
