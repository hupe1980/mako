#![expect(
    clippy::doc_markdown,
    reason = "a pedantic style lint this crate does not adopt"
)]
//! CloudEvents 1.0 envelope types for `mako-markt`.
//!
//! Two flavours:
//! - [`InboundMakoEvent`] — CloudEvents POSTed by `makod` to the `marktd` ingest endpoint.
//! - [`MarktEvent`] — CloudEvents emitted by `marktd` itself (`de.mako.markt.*`) to ERP subscribers.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use uuid::Uuid;

// ── Inbound from makod ────────────────────────────────────────────────────────

/// A ProcessInitiated from an INVOIC carries the original transport receipt instant.
#[must_use]
pub const fn invoice_receipt_pid(pid: u32) -> bool {
    matches!(pid, 31_001..=31_011)
}

/// CloudEvents 1.0 structured-mode JSON envelope as sent by `makod`.
///
/// `makod` POSTs this to `POST /api/v1/mako/events` (the marktd ingest endpoint).
#[derive(Debug, Clone, Deserialize)]
pub struct InboundMakoEvent {
    /// CloudEvents `specversion` — `makod` sends `"1.0"`.
    pub specversion: String,
    /// Event ID — `makod` sets the ERP event's idempotency key, so a redelivery
    /// carries the same value.
    pub id: String,
    /// CloudEvents source — `"urn:mako:makod:tenant:{tenant}"`.
    pub source: String,
    /// CloudEvents type, e.g. `"de.mako.gpke.lieferbeginn.completed"`.
    #[serde(rename = "type")]
    pub ce_type: String,
    /// When the event occurred in `makod` (RFC 3339 on the wire).
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// `makod` process ID (UUID) the event belongs to; see [`Self::process_id`].
    pub subject: Option<String>,
    /// URI of the JSON schema `data` conforms to (e.g. a BO4E schema), when `makod` names one.
    pub dataschema: Option<String>,
    /// Media type of `data` — `makod` sends `"application/json"`.
    pub datacontenttype: Option<String>,
    // mako extension attributes
    /// Prüfidentifikator of the originating EDIFACT process.
    #[serde(default)]
    pub makopid: Option<u32>,
    /// Conversation ID (UUID) of the originating process; see [`Self::conv_id`].
    #[serde(default)]
    pub makoconvid: Option<String>,
    /// ID (UUID) of the `makod` domain event that caused this notification.
    #[serde(default)]
    pub makocausationid: Option<String>,
    /// Failure reason text; present only on a process-failed event.
    #[serde(default)]
    pub makofailreason: Option<String>,
    /// Workflow family name from the originating `makod` process
    /// (e.g. `"gpke-sperrung"`, `"gpke-lf-anmeldung"`, `"wim-device-change"`).
    ///
    /// Used by `marktd` `event_ingest` to derive `marktrole` for role-scoped
    /// ERP subscriber fan-out:
    /// - `*-lf` suffix → `"LF"` role
    /// - `wim-ersteinbau` → the explicit local role on the addressed leg
    /// - other `wim-*` prefix → `"MSB"` role
    /// - `mabis-*` prefix → `"BIKO"` role
    /// - everything else (gpke-*, geli-gas-*, gabi-gas-*) → `"NB"` role
    ///
    /// Absent on an event that does not come out of a workflow — a direct
    /// master-data write, say. `marktrole` is then `None` and the event
    /// fans out to every subscriber rather than to one role.
    #[serde(default)]
    pub makoworkflow: Option<String>,
    /// Actor class published by the originating process.
    #[serde(default)]
    pub makoakteur: Option<String>,
    /// ERC code of the originating APERAK rejection.
    #[serde(default)]
    pub makoerc: Option<String>,
    /// W3C Trace Context `traceparent` header value (B10).
    ///
    /// Format: `"00-{trace-id}-{parent-id}-{flags}"` per W3C Trace Context 1.0.
    /// Injected by `makod` outbox from the current OpenTelemetry span context.
    /// Forwarded by `marktd` fan-out to all subscribers so that L3 services
    /// (`processd`, `invoicd`, `edmd`) can continue the distributed trace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
    /// W3C Trace Context `tracestate` header value (B10).
    ///
    /// Vendor-specific trace state bag forwarded unchanged through the pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<String>,
    /// Event payload as `makod` produced it.
    pub data: serde_json::Value,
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

impl InboundMakoEvent {
    /// The local Marktrolle stamped on a recipient-specific Ersteinbau event.
    #[must_use]
    pub fn ersteinbau_own_role(&self) -> Option<&str> {
        self.data["own_role"]
            .as_str()
            .filter(|role| matches!(*role, "MSB" | "LF" | "NB"))
    }

    /// Forward this engine event with its occurrence time and the local role for subscriber routing.
    #[must_use]
    pub fn into_markt_event(self, tenant: &str) -> MarktEvent {
        let marktrole = if self.makoworkflow.as_deref() == Some("wim-ersteinbau") {
            self.ersteinbau_own_role().map(str::to_owned)
        } else {
            marktrole_from_workflow(self.makoworkflow.as_deref())
        };
        let mut event = MarktEvent::new(
            tenant,
            self.ce_type,
            self.subject.unwrap_or(self.id),
            self.data,
        )
        .with_extensions(EventExtensions {
            marktrole,
            makoconvid: self.makoconvid,
            makopid: self.makopid,
            makoerc: self.makoerc,
            makoworkflow: self.makoworkflow,
            traceparent: self.traceparent,
            tracestate: self.tracestate,
            ..Default::default()
        });
        event.time = self.time;
        event.dataschema = self.dataschema;
        event.makoakteur = self.makoakteur;
        event
    }

    /// Return the `process_id` (UUID) from the `subject` field.
    ///
    /// Returns `None` if the subject is absent or not a valid UUID v4.
    #[must_use]
    pub fn process_id(&self) -> Option<Uuid> {
        self.subject.as_deref().and_then(|s| s.parse().ok())
    }

    /// Return the `conversation_id` UUID from the `makoconvid` extension.
    #[must_use]
    pub fn conv_id(&self) -> Option<Uuid> {
        self.makoconvid.as_deref().and_then(|s| s.parse().ok())
    }
}

// ── marktd-emitted events ─────────────────────────────────────────────────────

/// An event emitted by `marktd` itself (`de.mako.markt.*`).
///
/// Produced by the event enrichment pipeline and broadcast to the fan-out worker
/// via an unbounded MPSC sender.
///
/// L3 services (`invoicd`, `edmd`, `processd`) receive this struct deserialized from
/// the JSON webhook body posted by `marktd`'s fan-out worker.
///
/// # CloudEvents extensions (§3.3: lowercase alphanumeric)
///
/// | Field | Description |
/// |---|---|
/// | `marktmaloid` | Resolved Marktlokations-ID |
/// | `marktmeloid` | Resolved Messlokations-ID |
/// | `marktrole` | Marktrolle: `"NB"`, `"LF"`, `"MSB"`, `"BIKO"`, `"UNB"` |
/// | `markterpref` | ERP-supplied idempotency key |
/// | `makopid` | Forwarded BDEW Prüfidentifikator |
/// | `makoworkflow` | Forwarded workflow family name |
/// | `makoerc` | Forwarded BDEW ERC error code (on `aperak.rejected`) |
/// | `traceparent` | W3C Trace Context `traceparent` (B10, forwarded from inbound event) |
/// | `tracestate` | W3C Trace Context `tracestate` (B10, vendor trace-state bag) |
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarktEvent {
    /// CloudEvents `specversion` — always `"1.0"`.
    pub specversion: String,
    /// Unique idempotency key for this event (UUID v4).
    pub id: String,
    /// CloudEvents source — `"urn:mako:marktd:tenant:{tenant}"` (the workspace
    /// convention, matching `mako_service::source("marktd", tenant)`).
    pub source: String,
    /// CloudEvents type, e.g. `"de.mako.markt.malo.updated"`.
    #[serde(rename = "type")]
    pub ce_type: String,
    /// Occurrence time, preserved when forwarding a makod event (RFC 3339).
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    /// Business subject (e.g. MaLo-ID or process ID).
    pub subject: String,
    /// Media type of `data` — always `"application/json"`.
    pub datacontenttype: String,
    /// Schema URI published by the producer of the forwarded payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataschema: Option<String>,
    // markt extension attributes (CloudEvents §3.3: lowercase alphanumeric)
    /// Marktlokations-ID the event resolves to; absent when it concerns no MaLo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktmaloid: Option<String>,
    /// Messlokations-ID the event resolves to; absent when it concerns no MeLo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktmeloid: Option<String>,
    /// Canonical `marktrole` value (e.g. `"NB"`, `"LF"`, `"MSB"`, `"BIKO"`, `"UNB"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktrole: Option<String>,
    /// Sparte this event is about — `"STROM"` or `"GAS"`.
    ///
    /// A subscriber's `sparten` filter is matched against this. Absent means the
    /// event is not Sparte-scoped (a Marktpartner, a subscription test) and
    /// therefore matches every filter; it must never be omitted merely because
    /// the producer did not bother to set it, since that silently turns the
    /// filter off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marktsparte: Option<String>,
    /// ERP-supplied `Idempotency-Key` from the originating command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markterpref: Option<String>,
    // ── Forwarded `mako*` extension attributes from the originating makod event ─
    /// Conversation ID of the originating EDIFACT process.
    ///
    /// Forwarded from the `makoconvid` CloudEvents extension set by `makod`.
    /// Enables subscribers to correlate events back to the EDIFACT conversation
    /// (UNB…UNZ exchange) without parsing the `data` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makoconvid: Option<String>,
    /// Prüfidentifikator of the originating EDIFACT process.
    ///
    /// Forwarded from the `makopid` CloudEvents extension set by `makod` and
    /// preserved by `marktd` so that L3 subscribers (e.g. `edmd`, `processd`) can
    /// filter events without parsing the `data` payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makopid: Option<u32>,
    /// Workflow family name of the originating `makod` process
    /// (e.g. `"gpke-lf-anmeldung"`, `"wim-device-change"`).
    ///
    /// Forwarded from `makoworkflow`; used by L3 services for fine-grained
    /// routing without PID ambiguity (PID 17115 exists in both NB and LF roles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makoworkflow: Option<String>,
    /// BDEW ERC error code from an `AperakRejected` event
    /// (e.g. `"E01"`, `"Z29"`).
    ///
    /// Forwarded from the `makoerc` CloudEvents extension; present only when
    /// `ce_type == "de.mako.engine.aperak.rejected"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makoerc: Option<String>,
    /// Actor class of the originating engine event, as measured by processd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub makoakteur: Option<String>,
    /// W3C Trace Context `traceparent` — forwarded unchanged from the inbound `makod` event.
    ///
    /// Subscribers MUST propagate this as the `traceparent` HTTP header when
    /// making downstream calls so the distributed trace spans the full
    /// `makod → marktd → processd/invoicd/edmd` pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceparent: Option<String>,
    /// W3C Trace Context `tracestate` — vendor trace-state bag forwarded unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracestate: Option<String>,
    /// BO4E payload (`_typ` + camelCase fields).
    pub data: serde_json::Value,
}

impl MarktEvent {
    /// Construct a new `MarktEvent` with sensible defaults.
    #[must_use]
    pub fn new(
        tenant: &str,
        ce_type: impl Into<String>,
        subject: impl Into<String>,
        data: serde_json::Value,
    ) -> Self {
        Self {
            specversion: "1.0".into(),
            id: Uuid::new_v4().to_string(),
            source: format!("urn:mako:marktd:tenant:{tenant}"),
            ce_type: ce_type.into(),
            time: OffsetDateTime::now_utc(),
            subject: subject.into(),
            datacontenttype: "application/json".into(),
            dataschema: None,
            marktmaloid: None,
            marktmeloid: None,
            marktrole: None,
            marktsparte: None,
            markterpref: None,
            makoconvid: None,
            makopid: None,
            makoworkflow: None,
            makoerc: None,
            makoakteur: None,
            traceparent: None,
            tracestate: None,
            data,
        }
    }

    /// Set all extension attributes from a bulk options struct.
    #[must_use]
    pub fn with_extensions(mut self, ext: EventExtensions) -> Self {
        self.marktmaloid = ext.marktmaloid;
        self.marktmeloid = ext.marktmeloid;
        self.marktrole = ext.marktrole;
        self.marktsparte = ext.marktsparte;
        self.markterpref = ext.markterpref;
        self.makoconvid = ext.makoconvid;
        self.makopid = ext.makopid;
        self.makoworkflow = ext.makoworkflow;
        self.makoerc = ext.makoerc;
        self.traceparent = ext.traceparent;
        self.tracestate = ext.tracestate;
        self
    }
}

/// `markt*` + forwarded `mako*` CloudEvents extension attributes for ergonomic construction.
#[derive(Debug, Default, Clone)]
pub struct EventExtensions {
    /// Sets [`MarktEvent::marktmaloid`].
    pub marktmaloid: Option<String>,
    /// Sets [`MarktEvent::marktmeloid`].
    pub marktmeloid: Option<String>,
    /// Sets [`MarktEvent::marktrole`] (`"NB"`, `"LF"`, `"MSB"`, `"BIKO"`, `"UNB"`).
    pub marktrole: Option<String>,
    /// `"STROM"` / `"GAS"` — the subscriber `sparten` filter matches on this.
    pub marktsparte: Option<String>,
    /// Sets [`MarktEvent::markterpref`] — the ERP's `Idempotency-Key`.
    pub markterpref: Option<String>,
    /// Forwarded `makoconvid` from originating `InboundMakoEvent`.
    pub makoconvid: Option<String>,
    /// Forwarded `makopid` from originating `InboundMakoEvent`.
    pub makopid: Option<u32>,
    /// Forwarded `makoworkflow` from originating `InboundMakoEvent`.
    pub makoworkflow: Option<String>,
    /// Forwarded `makoerc` from originating `InboundMakoEvent`.
    pub makoerc: Option<String>,
    /// W3C Trace Context `traceparent` — forwarded from the originating `makod` event (B10).
    ///
    /// Set this from `InboundMakoEvent.traceparent` to enable distributed tracing
    /// across the full `makod → marktd → processd/invoicd/edmd` chain.
    pub traceparent: Option<String>,
    /// W3C Trace Context `tracestate` — vendor trace-state bag (B10).
    pub tracestate: Option<String>,
}

// CloudEvent webhook signing/verification lives in `mako_service::webhook`
// (`sign` / `verify_request`) — the one canonical HMAC-SHA256 implementation, shared
// by every emitter and verifier. Do not add a second copy here.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarding_preserves_the_engine_evidence_on_a_rejection() {
        let event: InboundMakoEvent = serde_json::from_value(serde_json::json!({
            "id":"delivery", "source":"/makod", "specversion":"1.0",
            "type":mako_events::mako::APERAK_REJECTED, "time":"2026-11-05T10:30:00Z",
            "subject":"process", "data":{}, "makoakteur":"freigabe-geaendert", "makoerc":"Z29"
        }))
        .unwrap();
        let time = event.time;
        let forwarded = event.into_markt_event("stadtwerk");
        assert_eq!(forwarded.time, time);
        assert_eq!(forwarded.makoakteur.as_deref(), Some("freigabe-geaendert"));
        assert_eq!(forwarded.makoerc.as_deref(), Some("Z29"));
    }

    #[test]
    fn makoworkflow_deserializes_from_cloudevent_json() {
        let json = r#"{
            "specversion": "1.0",
            "id": "evt-001",
            "source": "urn:mako:makod:tenant:9900000000001",
            "type": "de.mako.gpke.lieferbeginn.completed",
            "time": "2025-10-01T10:00:00Z",
            "makopid": 55003,
            "makoconvid": "a0000000-0000-0000-0000-000000000001",
            "makocausationid": "b0000000-0000-0000-0000-000000000002",
            "makoworkflow": "gpke-supplier-change",
            "data": {}
        }"#;
        let event: InboundMakoEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.makoworkflow.as_deref(), Some("gpke-supplier-change"));
    }

    #[test]
    fn the_ersteinbau_subscription_role_is_the_local_party() {
        let mut event: InboundMakoEvent = serde_json::from_value(serde_json::json!({
            "specversion":"1.0","id":"evt-21029","source":"makod","type":"de.mako.engine.process.initiated",
            "time":"2026-07-07T08:00:00Z","makoworkflow":"wim-ersteinbau",
            "data":{"empfaengerrolle":"LF","own_role":"MSB"}
        })).unwrap();
        assert_eq!(event.ersteinbau_own_role(), Some("MSB"));
        for role in [serde_json::Value::Null, serde_json::json!("unknown")] {
            event.data["own_role"] = role;
            assert_eq!(event.ersteinbau_own_role(), None);
        }
    }

    #[test]
    fn makoworkflow_absent_deserializes_to_none() {
        let json = r#"{
            "specversion": "1.0",
            "id": "evt-002",
            "source": "urn:mako:makod:tenant:9900000000001",
            "type": "de.mako.gpke.lieferbeginn.completed",
            "time": "2025-10-01T10:00:00Z",
            "data": {}
        }"#;
        let event: InboundMakoEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.makoworkflow, None);
    }

    #[test]
    fn markt_event_source_prefix() {
        let event = MarktEvent::new(
            "9900000000001",
            mako_events::markt::MALO_UPDATED,
            "DE000000000001",
            serde_json::json!({}),
        );
        assert!(event.source.starts_with("urn:mako:marktd:tenant:"));
    }

    #[test]
    fn markt_event_with_extensions_sets_marktrole() {
        let event = MarktEvent::new(
            "9900000000001",
            mako_events::markt::MALO_UPDATED,
            "DE000000000001",
            serde_json::json!({}),
        )
        .with_extensions(EventExtensions {
            marktrole: Some("NB".into()),
            ..Default::default()
        });
        assert_eq!(event.marktrole.as_deref(), Some("NB"));

        // Verify round-trip serialization includes marktrole (legacy mdmrole must be absent)
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["marktrole"], "NB");
        assert!(
            json.get("mdmrole").is_none(),
            "must not emit legacy mdmrole field"
        );
    }

    #[test]
    fn markt_event_roundtrip_json() {
        let orig = MarktEvent::new(
            "9900000000001",
            mako_events::markt::VERSORGUNG_BELIEFERT,
            "51238696012",
            serde_json::json!({"lieferstatus": "Beliefert"}),
        )
        .with_extensions(EventExtensions {
            marktmaloid: Some("51238696012".into()),
            marktrole: Some("LF".into()),
            makopid: Some(55003),
            ..Default::default()
        });
        let json = serde_json::to_string(&orig).unwrap();
        let back: MarktEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back.marktmaloid, orig.marktmaloid);
        assert_eq!(back.marktrole, orig.marktrole);
        assert_eq!(back.makopid, orig.makopid);
        assert_eq!(back.ce_type, mako_events::markt::VERSORGUNG_BELIEFERT);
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
