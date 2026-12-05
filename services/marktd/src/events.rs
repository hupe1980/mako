//! Engine input and locally derived market routing on the shared event envelope.

use mako_service::CloudEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) mod records;

pub type InboundMakoEvent = CloudEvent<EngineExtensions>;
pub type MarktEvent = CloudEvent<MarketExtensions>;

#[derive(Debug, Clone, Deserialize)]
pub struct EngineExtensions {
    /// Upstream conversation shared by all derived publications.
    pub correlationid: Option<String>,
    pub makoconvid: Option<String>,
    pub makopid: Option<u32>,
    pub makoworkflow: Option<String>,
    pub makoerc: Option<String>,
    pub makoakteur: Option<String>,
    pub traceparent: Option<String>,
    pub tracestate: Option<String>,
    pub makocausationid: Option<String>,
    pub makofailreason: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct MarketExtensions {
    /// Upstream conversation shared by all derived publications.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlationid: Option<String>,
    /// ID of the direct incoming event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub causationid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktmaloid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktmeloid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktrole: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktsparte: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markterpref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub makoconvid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub makopid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub makoworkflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub makoerc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub makoakteur: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<String>,
}

pub(crate) fn typed_market_event<P: mako_service::EventPayload>(
    tenant: &str,
    subject: impl Into<String>,
    payload: &P,
    extensions: MarketExtensions,
) -> Result<MarktEvent, serde_json::Error> {
    let mut event = markt_event(
        tenant,
        P::TYPE,
        subject,
        serde_json::to_value(payload)?,
        extensions,
    );
    event.dataschema = Some(P::DATASCHEMA.map_or_else(
        || mako_service::cloudevent::schema_url(P::TYPE),
        str::to_owned,
    ));
    Ok(event)
}

/// Build a market publication. Explicit Sparte has priority over the payload.
#[must_use]
pub fn markt_event(
    tenant: &str,
    kind: impl Into<String>,
    subject: impl Into<String>,
    data: Value,
    mut extensions: MarketExtensions,
) -> MarktEvent {
    if extensions.marktsparte.is_none() {
        extensions.marktsparte = data
            .get("sparte")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    let key = extensions
        .marktmaloid
        .clone()
        .or_else(|| extensions.marktmeloid.clone());
    let event = CloudEvent::new_with_extensions(
        mako_service::source("marktd", tenant),
        kind,
        subject,
        data,
        extensions,
    );
    match key {
        Some(key) => event.with_partition_key(key),
        None => event,
    }
}

#[must_use]
pub fn process_id(event: &InboundMakoEvent) -> Option<uuid::Uuid> {
    event.subject.as_deref()?.parse().ok()
}

/// Refuse unknown handling labels so forwarding cannot silently reduce a producer's restrictions.
#[must_use]
pub fn accepts_handling(event: &InboundMakoEvent) -> bool {
    let classification = event.dataclassification.as_deref();
    matches!(
        classification,
        None | Some("public" | "internal" | "confidential" | "restricted")
    ) && matches!(
        (
            event.dataregulation.as_deref(),
            event.datacategory.as_deref()
        ),
        (None, None)
            | (
                Some("GDPR"),
                Some("standard" | "sensitive" | "special-category")
            )
    )
}

/// A new marktd publication keeps the occurrence time and derives routing locally.
#[must_use]
pub fn forward(event: InboundMakoEvent, tenant: &str) -> MarktEvent {
    let ext = event.extensions;
    let correlation = ext
        .correlationid
        .or_else(|| ext.makoconvid.clone())
        .unwrap_or_else(|| event.id.clone());
    let workflow = ext.makoworkflow.as_deref();
    let role = event.data["own_role"].as_str();
    let marktrole = match workflow {
        Some("wim-ersteinbau") => role
            .filter(|r| matches!(*r, "MSB" | "LF" | "NB"))
            .map(str::to_owned),
        Some("emob-zuordnungsende") => role
            .filter(|r| matches!(*r, "LF" | "NB"))
            .map(str::to_owned),
        Some("emob-anmeldung" | "emob-abmeldung") => role.filter(|r| *r == "NB").map(str::to_owned),
        _ => marktrole_from_workflow(workflow),
    };
    let mut forwarded = markt_event(
        tenant,
        event.ce_type,
        event.subject.unwrap_or_default(),
        event.data,
        MarketExtensions {
            marktrole,
            correlationid: Some(correlation),
            causationid: Some(event.id),
            makoconvid: ext.makoconvid,
            makopid: ext.makopid,
            makoworkflow: ext.makoworkflow,
            makoerc: ext.makoerc,
            makoakteur: ext.makoakteur,
            traceparent: ext.traceparent,
            tracestate: ext.tracestate,
            ..Default::default()
        },
    );
    if let Some(key) = event.partitionkey {
        forwarded = forwarded.with_partition_key(key);
    }
    // A republished payload retains any stricter handling chosen upstream.
    forwarded.dataclassification = stricter(
        forwarded.dataclassification,
        event.dataclassification,
        &["public", "internal", "confidential", "restricted"],
    );
    forwarded.datacategory = stricter(
        forwarded.datacategory,
        event.datacategory,
        &["standard", "sensitive", "special-category"],
    );
    if event.dataregulation.is_some() {
        forwarded.dataregulation = event.dataregulation;
    }
    forwarded.time = event.time;
    forwarded.dataschema = event.dataschema;
    forwarded
}

fn stricter(local: Option<String>, upstream: Option<String>, levels: &[&str]) -> Option<String> {
    let rank = |value: &Option<String>| levels.iter().position(|&s| Some(s) == value.as_deref());
    if rank(&upstream) > rank(&local) {
        upstream
    } else {
        local
    }
}

fn marktrole_from_workflow(workflow_name: Option<&str>) -> Option<String> {
    let name = workflow_name.filter(|s| !s.is_empty())?;
    let role = if name.ends_with("-lf") || name.contains("-lf-") {
        // "-lf" suffix:  gpke-sperrung-lf, geli-gas-sperrung-lf, …
        // "-lf-" infix:  gpke-lf-anmeldung, gpke-lf-abmeldung, …
        "LF"
    } else if name.starts_with("wim-") {
        "MSB"
    } else if name.starts_with("mabis-") {
        "BIKO"
    } else {
        // gpke-*, geli-gas-*, gabi-gas-*, dvgw-* — NB is the default
        "NB"
    };
    Some(role.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn engine_wire() -> Value {
        serde_json::json!({
            "specversion": "1.0", "id": "first-hop", "source": "urn:example:engine",
            "type": mako_events::mako::PROCESS_COMPLETED, "time": "2026-11-21T10:12:13+01:00",
            "data": {"own_role": "LF", "sparte": "GAS"}, "makoworkflow": "wim-ersteinbau",
            "datacontenttype": "text/plain", "makofailreason": "engine only", "makocausationid": "cause",
            "marktrole": "NB", "marktsparte": "STROM", "marktmaloid": "untrusted",
            "marktmeloid": "untrusted", "markterpref": "untrusted",
            "makoakteur": "system", "makoerc": "E01", "tracestate": "vendor=value",
            "traceparent": "00-01234567890123456789012345678901-0123456789012345-01"
        })
    }

    #[test]
    fn forwarding_derives_routing_and_preserves_evidence() {
        let wire = engine_wire();
        let out = forward(serde_json::from_value(wire.clone()).unwrap(), "local");
        let published = serde_json::to_value(out).unwrap();
        assert!(published.get("subject").is_none());
        assert_eq!(published["correlationid"], wire["id"]);
        assert_eq!(published["causationid"], wire["id"]);
        assert_ne!(published["id"], wire["id"]);
        assert_eq!(published["marktrole"], "LF");
        assert_eq!(published["marktsparte"], "GAS");
        assert_eq!(published["datacontenttype"], "application/json");
        for key in [
            "marktmaloid",
            "marktmeloid",
            "markterpref",
            "makofailreason",
            "makocausationid",
        ] {
            assert!(published.get(key).is_none(), "{key}");
        }
        for key in [
            "time",
            "data",
            "makoakteur",
            "makoerc",
            "tracestate",
            "traceparent",
        ] {
            assert_eq!(published[key], wire[key], "{key}");
        }
        let mut wire = wire;
        wire["data"]["own_role"] = "unknown".into();
        let out = forward(serde_json::from_value(wire).unwrap(), "local");
        assert!(out.extensions.marktrole.is_none());
    }

    #[test]
    fn modell_2_forwards_the_lf_role_only_on_the_assignment_end_leg() {
        let mut wire = engine_wire();
        wire["makoworkflow"] = "emob-zuordnungsende".into();
        let event = forward(serde_json::from_value(wire.clone()).unwrap(), "local");
        assert_eq!(event.extensions.marktrole.as_deref(), Some("LF"));
        wire["makoworkflow"] = "emob-anmeldung".into();
        let event = forward(serde_json::from_value(wire).unwrap(), "local");
        assert!(event.extensions.marktrole.is_none());
    }

    #[test]
    fn forward_keeps_the_chain_and_stricter_upstream_handling() {
        let mut wire = engine_wire();
        wire["subject"] = "subject".into();
        wire["partitionkey"] = "aggregate".into();
        wire["correlationid"] = "conversation".into();
        wire["dataclassification"] = "restricted".into();
        wire["dataregulation"] = "GDPR".into();
        wire["datacategory"] = "sensitive".into();
        let event = serde_json::from_value(wire).unwrap();
        assert!(accepts_handling(&event));
        let event = forward(event, "local");
        assert_eq!(
            event.extensions.correlationid.as_deref(),
            Some("conversation")
        );
        assert_eq!(event.extensions.causationid.as_deref(), Some("first-hop"));
        assert_eq!(event.partitionkey.as_deref(), Some("aggregate"));
        assert_eq!(event.dataclassification.as_deref(), Some("restricted"));
        assert_eq!(event.datacategory.as_deref(), Some("sensitive"));
    }

    #[test]
    fn unknown_or_incomplete_handling_is_refused() {
        for (regulation, category, classification) in [
            ("GDPR", "unrecognised", "restricted"),
            ("", "standard", "public"),
            ("GDPR", "standard", "unrecognised"),
        ] {
            let mut wire = engine_wire();
            wire["dataregulation"] = regulation.into();
            wire["datacategory"] = category.into();
            wire["dataclassification"] = classification.into();
            assert!(!accepts_handling(&serde_json::from_value(wire).unwrap()));
        }
    }

    #[test]
    fn invalid_engine_attributes_fail_before_forwarding() {
        for (key, value) in [
            ("makopid", "55002"),
            ("time", "yesterday"),
            ("specversion", "0.3"),
        ] {
            let mut wire = engine_wire();
            wire[key] = value.into();
            assert!(
                serde_json::from_value::<InboundMakoEvent>(wire).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn explicit_market_sparte_has_priority() {
        let extensions = MarketExtensions {
            marktsparte: Some("GAS".into()),
            marktmaloid: Some("malo".into()),
            marktmeloid: Some("melo".into()),
            ..Default::default()
        };
        let event = markt_event(
            "t",
            mako_events::markt::MALO_UPDATED,
            "s",
            serde_json::json!({"sparte": "STROM"}),
            extensions,
        );
        assert_eq!(event.extensions.marktsparte.as_deref(), Some("GAS"));
        assert_eq!(event.partitionkey.as_deref(), Some("malo"));
    }

    #[test]
    fn lf_suffix_maps_to_lf() {
        assert_eq!(
            marktrole_from_workflow(Some("gpke-sperrung-lf")),
            Some("LF".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("geli-gas-sperrung-lf")),
            Some("LF".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("gpke-ankuendigung-zuordnung-lf")),
            Some("LF".into())
        );
    }

    #[test]
    fn lf_infix_maps_to_lf() {
        assert_eq!(
            marktrole_from_workflow(Some("gpke-lf-anmeldung")),
            Some("LF".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("gpke-lf-abmeldung")),
            Some("LF".into())
        );
    }

    #[test]
    fn wim_prefix_maps_to_msb() {
        assert_eq!(
            marktrole_from_workflow(Some("wim-device-change")),
            Some("MSB".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("wim-gas-anmeldung")),
            Some("MSB".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("wim-insrpt")),
            Some("MSB".into())
        );
    }

    #[test]
    fn mabis_prefix_maps_to_biko() {
        assert_eq!(
            marktrole_from_workflow(Some("mabis-bilanzkreisabrechnung")),
            Some("BIKO".into())
        );
    }

    #[test]
    fn gpke_and_gas_map_to_nb() {
        for name in &[
            "gpke-supplier-change",
            "gpke-sperrung",
            "gpke-konfiguration",
            "geli-gas-lieferbeginn",
            "geli-gas-sperrung-nb",
            "gabi-gas-mmma",
        ] {
            assert_eq!(
                marktrole_from_workflow(Some(name)),
                Some("NB".into()),
                "expected NB for {name}"
            );
        }
    }

    #[test]
    fn none_and_empty_return_none() {
        assert_eq!(marktrole_from_workflow(None), None);
        assert_eq!(marktrole_from_workflow(Some("")), None);
    }
}
