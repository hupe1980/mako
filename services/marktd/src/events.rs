//! Engine input and locally derived market routing on the shared event envelope.

use mako_service::CloudEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type InboundMakoEvent = CloudEvent<EngineExtensions>;
pub type MarktEvent = CloudEvent<MarketExtensions>;

#[derive(Debug, Clone, Deserialize)]
pub struct EngineExtensions {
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
    CloudEvent::new_with_extensions(
        mako_service::source("marktd", tenant),
        kind,
        subject,
        data,
        extensions,
    )
}

#[must_use]
pub fn process_id(event: &InboundMakoEvent) -> Option<uuid::Uuid> {
    event.subject.as_deref()?.parse().ok()
}

/// A new marktd publication keeps the occurrence time and derives routing locally.
#[must_use]
pub fn forward(event: InboundMakoEvent, tenant: &str) -> MarktEvent {
    let ext = event.extensions;
    let marktrole = if ext.makoworkflow.as_deref() == Some("wim-ersteinbau") {
        event.data["own_role"]
            .as_str()
            .filter(|role| matches!(*role, "MSB" | "LF" | "NB"))
            .map(str::to_owned)
    } else {
        marktrole_from_workflow(ext.makoworkflow.as_deref())
    };
    let mut forwarded = markt_event(
        tenant,
        event.ce_type,
        event.subject.unwrap_or(event.id),
        event.data,
        MarketExtensions {
            marktrole,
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
    forwarded.time = event.time;
    forwarded.dataschema = event.dataschema;
    forwarded
}

fn marktrole_from_workflow(workflow_name: Option<&str>) -> Option<String> {
    let name = workflow_name.filter(|s| !s.is_empty())?;
    let role = if name.ends_with("-lf") || name.contains("-lf-") {
        // "-lf" suffix:  gpke-sperrung-lf, geli-gas-stornierung-lf, …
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
        assert_eq!(published["subject"], wire["id"]);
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
    }

    #[test]
    fn lf_suffix_maps_to_lf() {
        assert_eq!(
            marktrole_from_workflow(Some("gpke-sperrung-lf")),
            Some("LF".into())
        );
        assert_eq!(
            marktrole_from_workflow(Some("geli-gas-stornierung-lf")),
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
