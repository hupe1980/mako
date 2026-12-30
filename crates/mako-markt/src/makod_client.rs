#![expect(
    clippy::doc_markdown,
    reason = "a pedantic style lint this crate does not adopt"
)]
//! HTTP client for `makod` admin APIs.
//!
//! The MDM calls `makod` on these paths:
//! - `PUT /admin/partners/{mp_id}` — upsert a trading-partner record
//! - `POST /api/v1/commands` — forward an ERP command with enriched context
//!
//! All calls carry a named API key in `Authorization: Bearer <key>`.

use reqwest::Client;
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::error::MdmError;

// ── ForwardCommand ────────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/commands` on `makod`.
///
/// Serializes to the `ErpCommand` wire format:
/// `{ "command": "...", "marktrolle": "...", "payload": { "malo_id": "...", ... } }`
///
/// `malo_id` and `melo_id` are convenience fields that are merged into
/// `payload` during serialization — callers do not need to repeat them inside
/// the payload object.
#[derive(Debug)]
pub struct ForwardCommand {
    /// Command name from [`crate::commands`] (e.g. `wim.geraetewechsel.beauftragen`).
    pub command: String,
    /// Optional Marktrolle disambiguation (required for multi-role commands
    /// such as `wim.geraetewechsel.beauftragen`).
    pub marktrolle: Option<String>,
    /// Convenience field: merged into `payload` as `"malo_id"` on serialization.
    pub malo_id: Option<String>,
    /// Convenience field: merged into `payload` as `"melo_id"` on serialization.
    pub melo_id: Option<String>,
    /// Command-specific fields; a non-object value is replaced by an empty object.
    pub payload: serde_json::Value,
}

impl serde::Serialize for ForwardCommand {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // Merge malo_id / melo_id into payload so the wire format matches
        // makod's ErpCommand: `{ command, marktrolle?, payload: { malo_id?, ... } }`
        let mut merged = match &self.payload {
            serde_json::Value::Object(m) => m.clone(),
            _ => serde_json::Map::new(),
        };
        if let Some(ref id) = self.malo_id {
            merged
                .entry("malo_id")
                .or_insert_with(|| serde_json::Value::String(id.clone()));
        }
        if let Some(ref id) = self.melo_id {
            merged
                .entry("melo_id")
                .or_insert_with(|| serde_json::Value::String(id.clone()));
        }
        let field_count = if self.marktrolle.is_some() { 3 } else { 2 };
        let mut map = serializer.serialize_map(Some(field_count))?;
        map.serialize_entry("command", &self.command)?;
        if let Some(ref role) = self.marktrolle {
            map.serialize_entry("marktrolle", role)?;
        }
        map.serialize_entry("payload", &serde_json::Value::Object(merged))?;
        map.end()
    }
}

/// Delivery evidence for the two messages of one confirmed Strom Anmeldung.
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct LieferbeginnReceipts {
    /// Verified delivery of the confirmation to the applicant.
    #[serde(deserialize_with = "Option::deserialize")]
    pub confirmation: Option<DeliveryReceipt>,
    /// Verified delivery of the 55037 to the incumbent.
    #[serde(deserialize_with = "Option::deserialize")]
    pub supplier_notice: Option<DeliveryReceipt>,
}

/// Evidence retained by the party responsible for delivery.
#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DeliveryReceipt {
    /// How the receiver accepted this message.
    pub kind: ReceiptKind,
    /// Prüfidentifikator of this leg.
    pub pid: u32,
    /// Addressed Marktpartner.
    pub recipient: String,
    /// Durable entry that owns this delivery.
    #[schemars(with = "String")]
    pub outbox_id: uuid::Uuid,
    /// Event on the workflow stream that caused this message.
    #[schemars(with = "String")]
    pub cause_event_id: uuid::Uuid,
    /// Transport message identifier.
    pub message_id: String,
    /// Identifier of the signed receipt on an AS4 exchange.
    pub receipt_id: Option<String>,
    /// Time of the verified receipt or accepted local delivery.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub received_at: time::OffsetDateTime,
}

/// Transport assurance of the retained leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    /// AS4 verified the partner's signed receipt.
    SignedAs4,
    /// The addressed local party accepted the message in this deployment.
    Local,
}

/// `202 Accepted` response from `POST /api/v1/commands`.
///
/// makod serialises this in snake_case (`process_id`, `idempotency_key`).
#[derive(Debug, Deserialize)]
pub struct CommandAccepted {
    /// ID of the `makod` process the command started or addressed.
    pub process_id: uuid::Uuid,
    /// The command name, echoed back.
    pub command: String,
    /// The `Idempotency-Key` the request carried, echoed back.
    pub idempotency_key: Option<String>,
}

/// makod's verdict on a rehearsed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeUrteil {
    /// The door built the message and the pre-send check passes it.
    Besteht,
    /// The door or the pre-send check refuses it.
    Abgelehnt,
    /// makod declined to rehearse the command — the body is unchecked.
    NichtGeprueft,
}

/// What [`MakodClient::probe_command`] learned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandProbe {
    /// The verdict.
    pub urteil: ProbeUrteil,
    /// Where a refusal came from — `tuer` (the door) or `pruefung` (the
    /// profile) — as makod names it.
    pub stufe: Option<String>,
    /// makod's refusal code where it declined to rehearse.
    pub code: Option<String>,
    /// The refusal in makod's words.
    pub grund: Option<String>,
    /// The profile rules (`AHB-…`, `MIG-…`) the findings rest on.
    pub regeln: Vec<String>,
}

impl CommandProbe {
    /// Read makod's `Probe` answer.
    #[must_use]
    pub fn from_probe(probe: &serde_json::Value) -> Self {
        let text = |k: &str| probe.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let mut regeln: Vec<String> = Vec::new();
        for n in probe["nachrichten"].as_array().into_iter().flatten() {
            let segment_befunde = n["segmente"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|s| s["befunde"].as_array().into_iter().flatten());
            let lose = n["befunde"].as_array().into_iter().flatten();
            for b in segment_befunde.chain(lose) {
                if let Some(r) = b["regel"].as_str()
                    && !regeln.iter().any(|x| x == r)
                {
                    regeln.push(r.to_owned());
                }
            }
        }
        Self {
            urteil: if probe["urteil"] == "besteht" {
                ProbeUrteil::Besteht
            } else {
                ProbeUrteil::Abgelehnt
            },
            stufe: text("stufe"),
            code: None,
            grund: text("grund"),
            regeln,
        }
    }
}

// ── PartnerRecord (makod wire format) ─────────────────────────────────────────

/// Trading-partner record in `makod`'s admin API format.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MakodPartner {
    /// MP-ID (BDEW-/DVGW-Codenummer or GLN) the partner is keyed on.
    pub mp_id: String,
    /// Human-readable partner name, when known.
    pub display_name: Option<String>,
    /// BO4E market role — serialises as the BDEW code (e.g. `"LF"`), which is
    /// exactly the string makod's admin API expects.
    pub marktrolle: Option<rubo4e::current::Marktrolle>,
    /// Communication channels, sent to `makod` unchanged as JSON.
    pub channels: serde_json::Value,
}

// ── Client ────────────────────────────────────────────────────────────────────

/// Typed HTTP client for `makod` admin and command APIs.
///
/// Clone is cheap — the underlying `reqwest::Client` is `Arc`-backed.
#[derive(Clone)]
pub struct MakodClient {
    client: Client,
    base_url: String,
    api_key: SecretString,
}

impl std::fmt::Debug for MakodClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MakodClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl MakodClient {
    /// Construct a new client.
    ///
    /// `base_url` should be the cluster-internal URL, e.g. `http://makod:8080`.
    /// `api_key` is the named API key provisioned on `makod` with `--auth-key mdm=<token>`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying TLS/connection configuration is invalid, which
    /// cannot happen with the default `reqwest` settings.
    pub fn new(base_url: impl Into<String>, api_key: SecretString) -> Self {
        Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("reqwest client construction is infallible"),
            base_url: base_url.into(),
            api_key,
        }
    }

    /// Upsert a trading partner in `makod`'s partner directory.
    ///
    /// `PUT /admin/partners/{mp_id}`
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::MakodSync`] on HTTP error or network failure.
    pub async fn put_partner(&self, mp_id: &str, partner: &MakodPartner) -> Result<(), MdmError> {
        let url = format!("{}/admin/partners/{mp_id}", self.base_url);
        debug!(mp_id, "pushing partner to makod admin directory");
        let resp = self
            .client
            .put(&url)
            .bearer_auth(self.api_key.expose_secret())
            .json(partner)
            .send()
            .await
            .map_err(|e| MdmError::MakodSync(e.to_string()))?;

        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            warn!(mp_id, status, %body, "makod PUT /admin/partners failed");
            Err(MdmError::MakodSync(format!(
                "PUT /admin/partners/{mp_id} returned HTTP {status}: {body}"
            )))
        }
    }

    /// Forward an ERP command to `makod`.
    ///
    /// `POST /api/v1/commands`
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::MakodSync`] on HTTP error or network failure.
    pub async fn post_command(
        &self,
        idempotency_key: &str,
        cmd: &ForwardCommand,
    ) -> Result<CommandAccepted, MdmError> {
        self.send_command(idempotency_key, cmd, None, true).await
    }

    /// Forward a command `makod` attributes to `akteur` — the JSON of a
    /// `mako_engine::envelope::Akteur::Freigabe`, sent as the `Mako-Akteur`
    /// header: a person's approval the calling service relays.
    ///
    /// `makod` honours it only for a caller its Cedar policy grants
    /// `ActOnBehalf` and only for an approval; anything else is
    /// `403 actor_not_permitted`.
    ///
    /// # Errors
    ///
    /// As [`Self::post_command`].
    pub async fn post_command_on_behalf(
        &self,
        idempotency_key: &str,
        cmd: &ForwardCommand,
        akteur: &serde_json::Value,
    ) -> Result<CommandAccepted, MdmError> {
        self.send_command(idempotency_key, cmd, Some(akteur), true)
            .await
    }

    /// Require an acknowledgement for this exact handoff, using its original actor.
    pub async fn resume_command(
        &self,
        idempotency_key: &str,
        cmd: &ForwardCommand,
        actor: Option<&serde_json::Value>,
    ) -> Result<CommandAccepted, MdmError> {
        let ack = self
            .send_command(idempotency_key, cmd, actor, false)
            .await?;
        if ack.command != cmd.command || ack.idempotency_key.as_deref() != Some(idempotency_key) {
            return Err(MdmError::MakodSync(
                "makod acknowledged a different command or idempotency key".into(),
            ));
        }
        Ok(ack)
    }

    async fn send_command(
        &self,
        idempotency_key: &str,
        cmd: &ForwardCommand,
        akteur: Option<&serde_json::Value>,
        adopt_existing_process: bool,
    ) -> Result<CommandAccepted, MdmError> {
        let url = format!("{}/api/v1/commands", self.base_url);
        debug!(command = %cmd.command, idempotency_key, "forwarding command to makod");
        let mut req = self
            .client
            .post(&url)
            .bearer_auth(self.api_key.expose_secret())
            .header("Idempotency-Key", idempotency_key);
        if let Some(akteur) = akteur {
            req = req.header("Mako-Akteur", akteur.to_string());
        }
        let resp = req.json(cmd).send().await.map_err(|error| {
            if !adopt_existing_process && (error.is_connect() || error.is_timeout()) {
                MdmError::MakodDelivery { status: None }
            } else {
                MdmError::MakodSync(error.to_string())
            }
        })?;

        if resp.status().is_success() {
            resp.json::<CommandAccepted>()
                .await
                .map_err(|e| MdmError::MakodSync(e.to_string()))
        } else if resp.status() == reqwest::StatusCode::CONFLICT {
            // A start can adopt an existing process. A resume needs its own acknowledgement.
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            if !adopt_existing_process {
                return Err(MdmError::MakodConflict {
                    kind: body["code"].as_str().unwrap_or("unknown").to_owned(),
                    detail: body["detail"]
                        .as_str()
                        .unwrap_or("command refused")
                        .to_owned(),
                });
            }
            let outcome = classify_conflict(&body, &cmd.command, idempotency_key);
            if let Ok(ref accepted) = outcome {
                debug!(
                    idempotency_key,
                    process_id = %accepted.process_id,
                    "makod returned 409 duplicate_process — adopting the existing process"
                );
            }
            outcome
        } else {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            if status == 412
                && serde_json::from_str::<serde_json::Value>(&body)
                    .is_ok_and(|error| error["code"] == "confirmation_receipt_pending")
            {
                return Err(MdmError::ConfirmationReceiptPending);
            }
            if !adopt_existing_process {
                return Err(MdmError::MakodDelivery {
                    status: Some(status),
                });
            }
            warn!(status, %body, "makod POST /api/v1/commands failed");
            if status == 422
                && let Some(refused) = classify_refusal(&body)
            {
                return Err(refused);
            }
            Err(MdmError::MakodSync(format!(
                "POST /api/v1/commands returned HTTP {status}: {body}"
            )))
        }
    }

    /// Rehearse `cmd` at `makod` — `POST /api/v1/probe/{command}`: its door
    /// runs up to the pre-send check and nothing is written or sent.
    ///
    /// A `422` — makod declines to rehearse the command (not rehearsable, a
    /// Marktrolle it does not declare) — is answered as
    /// [`ProbeUrteil::NichtGeprueft`] with makod's `code` and `detail`, not
    /// as an error: the caller learns the body was not checked.
    ///
    /// # Errors
    ///
    /// [`MdmError::MakodSync`] when makod cannot be reached or answers
    /// anything but `200` or `422`.
    pub async fn probe_command(&self, cmd: &ForwardCommand) -> Result<CommandProbe, MdmError> {
        let url = format!("{}/api/v1/probe/{}", self.base_url, cmd.command);
        let wire = serde_json::to_value(cmd).map_err(|e| MdmError::MakodSync(e.to_string()))?;
        let mut body = serde_json::json!({ "payload": wire["payload"].clone() });
        if let Some(rolle) = &cmd.marktrolle {
            body["marktrolle"] = serde_json::Value::String(rolle.clone());
        }
        let resp = self
            .client
            .post(&url)
            .bearer_auth(self.api_key.expose_secret())
            .json(&body)
            .send()
            .await
            .map_err(|e| MdmError::MakodSync(e.to_string()))?;
        let status = resp.status();
        let answer: serde_json::Value = resp.json().await.unwrap_or_default();
        if status.is_success() {
            return Ok(CommandProbe::from_probe(&answer));
        }
        if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            return Ok(CommandProbe {
                urteil: ProbeUrteil::NichtGeprueft,
                stufe: None,
                code: answer
                    .get("code")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                grund: answer
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                regeln: Vec::new(),
            });
        }
        Err(MdmError::MakodSync(format!(
            "POST /api/v1/probe/{} returned HTTP {}: {answer}",
            cmd.command,
            status.as_u16()
        )))
    }

    /// Read the delivery receipts bound to the original Strom Anmeldung.
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::MakodSync`] if the evidence cannot be read.
    #[must_use = "an unreadable evidence store leaves delivery unknown"]
    pub async fn lieferbeginn_receipts(
        &self,
        process_id: uuid::Uuid,
    ) -> Result<LieferbeginnReceipts, MdmError> {
        let url = format!(
            "{}/api/v1/processes/{process_id}/lieferbeginn-receipts",
            self.base_url
        );
        let receipts: LieferbeginnReceipts = self
            .client
            .get(url)
            .bearer_auth(self.api_key.expose_secret())
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| MdmError::MakodSync(e.to_string()))?
            .json()
            .await
            .map_err(|e| MdmError::MakodSync(e.to_string()))?;
        for leg in receipts
            .confirmation
            .iter()
            .chain(&receipts.supplier_notice)
        {
            let signature_is_identified = match leg.kind {
                ReceiptKind::SignedAs4 => leg.receipt_id.as_ref().is_some_and(|id| !id.is_empty()),
                ReceiptKind::Local => leg.receipt_id.is_none(),
            };
            if !signature_is_identified || leg.message_id.is_empty() || leg.recipient.is_empty() {
                return Err(MdmError::MakodSync("incomplete delivery receipt".into()));
            }
        }
        if receipts
            .confirmation
            .as_ref()
            .is_some_and(|leg| !matches!(leg.pid, 55_002 | 55_078))
            || receipts
                .supplier_notice
                .as_ref()
                .is_some_and(|leg| leg.pid != 55_037)
        {
            return Err(MdmError::MakodSync(
                "delivery receipt belongs to another PID".into(),
            ));
        }
        Ok(receipts)
    }

    /// Fetch the BO4E `Rechnung` for a WiM billing process from makod.
    ///
    /// Calls `GET /api/v1/invoic/{process_id}/rechnung`.
    ///
    /// Returns `Ok(Some(value))` on success, `Ok(None)` on 404,
    /// and `Err` on network/HTTP errors.
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::MakodSync`] on HTTP error or network failure.
    pub async fn get_invoic_rechnung(
        &self,
        process_id: uuid::Uuid,
    ) -> Result<Option<serde_json::Value>, MdmError> {
        let url = format!("{}/api/v1/invoic/{process_id}/rechnung", self.base_url);
        debug!(%process_id, "fetching WiM rechnung from makod");
        let resp = self
            .client
            .get(&url)
            .bearer_auth(self.api_key.expose_secret())
            .send()
            .await
            .map_err(|e| MdmError::MakodSync(e.to_string()))?;

        if resp.status().is_success() {
            let value: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| MdmError::MakodSync(e.to_string()))?;
            Ok(Some(value))
        } else if resp.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            warn!(status, %process_id, %body, "makod GET invoic/rechnung failed");
            Err(MdmError::MakodSync(format!(
                "GET /api/v1/invoic/{process_id}/rechnung returned HTTP {status}: {body}"
            )))
        }
    }
}

// ── 409 classification ────────────────────────────────────────────────────────

/// Decide whether a `makod` 409 is an idempotent replay or a real rejection.
///
/// Split out from [`MakodClient::post_command`] so the decision can be tested
/// without an HTTP server: the classification is the part with the failure
/// modes, and it is decided from the body alone.
fn classify_conflict(
    body: &serde_json::Value,
    command: &str,
    idempotency_key: &str,
) -> Result<CommandAccepted, MdmError> {
    // `error` is the status's reason phrase; the machine-readable reason is
    // `code`, the key `mako_service::ApiError` renders it under.
    let kind = body.get("code").and_then(|v| v.as_str()).unwrap_or("");
    let detail = body
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("(no detail)")
        .to_owned();
    let process_id = body
        .get("process_id")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<uuid::Uuid>().ok());

    match (kind, process_id) {
        ("duplicate_process", Some(process_id)) => Ok(CommandAccepted {
            process_id,
            command: command.to_owned(),
            idempotency_key: Some(idempotency_key.to_owned()),
        }),
        // A `duplicate_process` we cannot correlate is not a success. Reporting
        // one without a usable id hands the caller a correlation that points at
        // no process, so the conflict is raised instead.
        ("duplicate_process", None) => Err(MdmError::MakodConflict {
            kind: "duplicate_process_without_id".to_owned(),
            detail: format!(
                "makod reported duplicate_process but the body carried no parseable \
                 process_id, so the existing process cannot be correlated: {detail}"
            ),
        }),
        _ => Err(MdmError::MakodConflict {
            kind: if kind.is_empty() {
                "unknown".to_owned()
            } else {
                kind.to_owned()
            },
            detail,
        }),
    }
}

/// makod's `422` as the caller's error, or `None` for a body that names no
/// code — a proxy's page, which says nothing about the command.
fn classify_refusal(body: &str) -> Option<MdmError> {
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    Some(MdmError::MakodRefused {
        code: body["code"].as_str()?.to_owned(),
        detail: body["detail"].as_str().unwrap_or("(no detail)").to_owned(),
    })
}

#[cfg(test)]
mod conflict_tests {
    use super::{MdmError, classify_conflict, classify_refusal};
    use serde_json::json;

    /// The at-least-once redelivery case: the command took effect on the first
    /// delivery, and the body names the process it created.
    #[test]
    fn duplicate_process_with_an_id_is_an_idempotent_success() {
        let id = "018f3c1e-0000-7000-8000-0000000000aa";
        let accepted = classify_conflict(
            &json!({ "error": "Conflict", "code": "duplicate_process", "process_id": id }),
            "gpke.lieferbeginn.anmelden",
            "k-1",
        )
        .expect("duplicate_process with an id is a success");
        assert_eq!(accepted.process_id.to_string(), id);
        assert_eq!(accepted.idempotency_key.as_deref(), Some("k-1"));
    }

    /// The defect this function exists to close.
    ///
    /// `invalid_state` (e.g. `bestaetigen` on an already-accepted process) is a
    /// 409 that carries no `process_id`, so it must surface as an error.
    /// Reported as a success whose `process_id` is `Uuid::nil()`, callers
    /// persist that nil UUID as a correlation handle: the real error vanishes
    /// and every later lookup against the stored id misses.
    #[test]
    fn invalid_state_is_an_error_not_a_nil_uuid_success() {
        let err = classify_conflict(
            &json!({
                "error":  "Conflict",
                "code":   "invalid_state",
                "detail": "cannot bestaetigen a process in state Abgeschlossen",
            }),
            "gpke.lieferbeginn.bestaetigen",
            "k-2",
        )
        .expect_err("invalid_state must not be reported as success");
        match err {
            MdmError::MakodConflict { kind, detail } => {
                assert_eq!(kind, "invalid_state");
                assert!(detail.contains("Abgeschlossen"), "detail lost: {detail}");
            }
            other => panic!("expected MakodConflict, got {other:?}"),
        }
    }

    /// A `duplicate_process` whose id is absent or unparseable cannot be
    /// correlated, so it is an error rather than a success with a fabricated id.
    #[test]
    fn duplicate_process_without_a_usable_id_is_an_error() {
        for body in [
            json!({ "code": "duplicate_process" }),
            json!({ "code": "duplicate_process", "process_id": "not-a-uuid" }),
        ] {
            let err = classify_conflict(&body, "cmd", "k")
                .expect_err("an uncorrelatable duplicate is not a success");
            assert!(
                matches!(err, MdmError::MakodConflict { ref kind, .. }
                         if kind == "duplicate_process_without_id"),
                "unexpected: {err:?}"
            );
        }
    }

    /// The reason phrase in `error` is not the code: a body naming
    /// `duplicate_process` only there is not an adoptable duplicate.
    #[test]
    fn the_reason_phrase_is_not_read_as_the_code() {
        let err = classify_conflict(
            &json!({
                "error": "duplicate_process",
                "process_id": "018f3c1e-0000-7000-8000-0000000000aa",
            }),
            "cmd",
            "k",
        )
        .expect_err("a code only in `error` is not a duplicate");
        assert!(
            matches!(err, MdmError::MakodConflict { ref kind, .. } if kind == "unknown"),
            "unexpected: {err:?}"
        );
    }

    /// An empty or unrecognised body must not fall through to success either.
    #[test]
    fn an_unrecognised_conflict_body_is_an_error() {
        let err = classify_conflict(&json!({}), "cmd", "k").expect_err("unknown 409 is an error");
        assert!(
            matches!(err, MdmError::MakodConflict { ref kind, .. } if kind == "unknown"),
            "unexpected: {err:?}"
        );
    }

    /// `MakodConflict` maps to 409, not 500: retrying will not help.
    #[test]
    fn a_command_conflict_is_reported_as_409() {
        let err = MdmError::MakodConflict {
            kind: "invalid_state".to_owned(),
            detail: "x".to_owned(),
        };
        assert_eq!(err.status_u16(), 409);
        assert_eq!(err.error_code(), "makod_conflict");
    }

    /// A 422 names what the caller can correct; a body without a code is a
    /// gateway failure and stays one.
    #[test]
    fn a_422_carries_makods_code_and_words() {
        let err = classify_refusal(r#"{"code":"invalid_payload","detail":"A05 needs a reason"}"#)
            .expect("a coded refusal");
        assert_eq!(err.status_u16(), 422);
        assert!(
            matches!(err, MdmError::MakodRefused { ref code, ref detail }
                     if code == "invalid_payload" && detail == "A05 needs a reason"),
            "unexpected: {err:?}"
        );
        for proxy in ["<html>", "{}"] {
            assert!(classify_refusal(proxy).is_none());
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::{CommandProbe, ProbeUrteil};

    /// A refused rehearsal carries makod's sentence and every rule its
    /// findings name, once each, whether on a segment or loose.
    #[test]
    fn a_refused_probe_names_its_rules() {
        let p = CommandProbe::from_probe(&serde_json::json!({
            "urteil": "abgelehnt", "stufe": "pruefung",
            "grund": "the UTILMD violates its AHB profile",
            "nachrichten": [{
                "segmente": [{ "befunde": [{ "text": "x", "regel": "AHB-1" }] },
                             { "befunde": [{ "text": "y", "regel": "AHB-1" }] }],
                "befunde": [{ "text": "z", "regel": "MIG-2" }, { "text": "w" }]
            }]
        }));
        assert_eq!(p.urteil, ProbeUrteil::Abgelehnt);
        assert_eq!(p.stufe.as_deref(), Some("pruefung"));
        assert_eq!(p.regeln, ["AHB-1", "MIG-2"]);
        let ok = CommandProbe::from_probe(&serde_json::json!({ "urteil": "besteht" }));
        assert_eq!(ok.urteil, ProbeUrteil::Besteht);
    }
}
