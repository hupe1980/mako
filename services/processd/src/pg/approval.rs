//! PostgreSQL implementation for `approval_queue`.

use mako_engine::lf_vorgang::Kuendigungsangaben;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rmcp::schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(rename_all = "PascalCase")]
pub enum QueueStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl std::fmt::Display for QueueStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "Pending"),
            Self::Approved => write!(f, "Approved"),
            Self::Rejected => write!(f, "Rejected"),
            Self::Expired => write!(f, "Expired"),
        }
    }
}

impl std::str::FromStr for QueueStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Pending" => Ok(Self::Pending),
            "Approved" => Ok(Self::Approved),
            "Rejected" => Ok(Self::Rejected),
            "Expired" => Ok(Self::Expired),
            other => Err(format!("unknown QueueStatus: {other:?}")),
        }
    }
}

/// Operator-visible reason for a failed approval handoff.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    rmcp::schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
pub enum DeliveryFailure {
    CommandRefused,
    ServiceUnavailable,
    HandoffUnconfirmed,
}

impl DeliveryFailure {
    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        use mako_markt::error::MdmError;
        match error.downcast_ref::<MdmError>() {
            Some(MdmError::MakodConflict { .. }) => Self::CommandRefused,
            Some(MdmError::MakodDelivery {
                status: None | Some(408 | 429 | 500..=599),
            }) => Self::ServiceUnavailable,
            Some(MdmError::MakodDelivery {
                status: Some(400..=499),
            }) => Self::CommandRefused,
            _ => Self::HandoffUnconfirmed,
        }
    }
}

/// Frozen approval facts for a confirmation with a dependent supplier notice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApprovedDispatch {
    /// The exact command body accepted by the operator.
    pub answer: serde_json::Value,
    pub actor: mako_engine::envelope::Freigabeauftrag,
    pub begruendung: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalQueueEntry {
    /// Frozen original and dated incumbent shares for a joint 55036 review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tranche_review: Option<crate::freigabe::TrancheReview>,
    pub id: Uuid,
    pub process_id: Uuid,
    /// Original BGM when the process has independently decidable documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_document: Option<String>,
    pub pid: i32,
    pub malo_id: Option<String>,
    /// Why the entry needs a person.
    pub grund: crate::freigabe::ApprovalReason,
    pub status: QueueStatus,
    /// `makod` command to dispatch when an operator approves. `None` means the
    /// approval carries no market message.
    pub approve_command: Option<String>,
    /// `makod` command to dispatch when an operator rejects. `None` means the
    /// rejection is recorded without a market message.
    pub reject_command: Option<String>,
    /// Marktrolle forwarded on the dispatched command.
    pub marktrolle: Option<String>,
    /// The dependent Meldepflicht command, dispatched after makod acknowledges the approved answer.
    /// Partner transport receipts belong to makod.
    pub followup_command: Option<String>,
    /// The body of [`Self::followup_command`]. Built at enqueue time, because
    /// the facts the Meldung states — the Altlieferant, the Zuordnungsende —
    /// are the ones that were true when the decision was taken, not the ones
    /// the projection holds when an operator gets to it.
    pub followup_payload: Option<serde_json::Value>,
    #[serde(skip)]
    pub(crate) followup_deadline: Option<OffsetDateTime>,
    #[serde(skip)]
    pub(crate) last_dispatch_failure: Option<OffsetDateTime>,
    #[serde(skip)]
    pub(crate) last_dispatch_failure_reason: Option<DeliveryFailure>,
    #[serde(skip)]
    pub(crate) approved_dispatch: Option<ApprovedDispatch>,
    #[serde(skip)]
    pub(crate) dispatch_due_at: Option<OffsetDateTime>,
    #[serde(skip)]
    pub(crate) confirmation_accepted_at: Option<OffsetDateTime>,
    /// The body [`Self::approve_command`] is dispatched with, frozen at
    /// enqueue: for a held Accept it is exactly what the automatic path would
    /// have sent, so the operator approves the answer they were shown. `None`
    /// means the answer is the operator's to state on approval (an Escalate).
    pub answer_payload: Option<serde_json::Value>,
    /// The body [`Self::reject_command`] is dispatched with, where it is known
    /// at enqueue — the business key the answer is addressed by. The
    /// Antwortcode of a refusal is always the operator's.
    pub reject_payload: Option<serde_json::Value>,
    /// The Entscheidungsbaum the enqueuing module decided this process with,
    /// recorded at enqueue — the tree whose Codeliste a refusal (and, through
    /// [`mako_pruefung::codes::zustimmung_tree_of`], an operator's Bestätigung)
    /// must draw its Antwortcode from. A code means something only inside its
    /// tree, so the decision routes check an operator's code against it.
    ///
    /// A commercial offer carries no EBD code.
    pub ablehnung_ebd: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub decided_at: Option<OffsetDateTime>,
    /// `sub` of the principal who decided this entry (§ 20 EnWG / GoBD).
    pub decided_by: Option<String>,
    pub tenant: String,
    /// Who proposed the answer this entry holds — the rule (the enqueuing
    /// module) that decided to hold or escalate it.
    pub vorschlag_quelle: mako_engine::envelope::Vorschlag,
    /// The proposal's fingerprint ([`vorschlag_sha256`]): the command and the
    /// body an approval dispatches with no operator input, written by
    /// [`PgApprovalQueue::enqueue`]. `None` where nothing complete was
    /// proposed — an escalation leaves the answer to the operator.
    pub vorschlag_sha256: Option<String>,
    /// The fingerprint ([`vorschlag_sha256`]) of the command and body the
    /// decision dispatched, written with the claim; `None` while pending and
    /// for a decision with no market message.
    pub gesendet_sha256: Option<String>,
}

impl ApprovalQueueEntry {
    /// A pending entry. Pair it with [`Self::with_commands`] unless the decision
    /// genuinely has no market message — the REST handler dispatches what is
    /// stored here and nothing else.
    pub fn pending(
        process_id: Uuid,
        pid: i32,
        malo_id: Option<String>,
        grund: crate::freigabe::ApprovalReason,
        expires_at: OffsetDateTime,
        tenant: String,
        regel: &str,
    ) -> Self {
        Self {
            tranche_review: None,
            id: Uuid::new_v4(),
            process_id,
            request_document: None,
            pid,
            malo_id,
            grund,
            status: QueueStatus::Pending,
            approve_command: None,
            reject_command: None,
            marktrolle: None,
            followup_command: None,
            followup_payload: None,
            followup_deadline: None,
            last_dispatch_failure: None,
            last_dispatch_failure_reason: None,
            approved_dispatch: None,
            dispatch_due_at: None,
            confirmation_accepted_at: None,
            answer_payload: None,
            reject_payload: None,
            ablehnung_ebd: None,
            expires_at,
            created_at: OffsetDateTime::now_utc(),
            decided_at: None,
            decided_by: None,
            tenant,
            vorschlag_quelle: mako_engine::envelope::Vorschlag::Regel {
                name: regel.to_owned(),
            },
            vorschlag_sha256: None,
            gesendet_sha256: None,
        }
    }

    /// The queue can display a MaLo even when the answer addresses only a MeLo.
    pub(crate) fn command_malo_id(&self, command: &str) -> Option<String> {
        if device_answer(command) {
            None
        } else {
            self.malo_id.clone()
        }
    }

    /// Selects the stored command, respecting an unresolved joint Tranche notice.
    #[must_use = "a held decision must be refused before claiming the entry"]
    pub fn decision_command(&self, approve: bool) -> Result<Option<&str>, DecisionRefusal> {
        if approve && self.tranche_review.is_some() {
            return Err(DecisionRefusal::TrancheInformationUnresolved);
        }
        Ok(if approve {
            self.approve_command.as_deref()
        } else {
            self.reject_command.as_deref()
        })
    }

    /// The fingerprint of what this entry proposes: the approve command with
    /// the body `decision_body` builds from the frozen answer alone. `None`
    /// where there is no approve command or the frozen answer is incomplete
    /// (an escalation), because then the operator states the answer and
    /// nothing was proposed.
    #[must_use]
    pub fn proposal_sha256(&self) -> Option<String> {
        let command = self.decision_command(true).ok()??;
        let body = decision_body(
            self,
            command,
            self.answer_payload.as_ref(),
            &OperatorAnswer::default(),
        )
        .ok()?;
        Some(vorschlag_sha256(command, &body))
    }

    /// Who a decision of this entry is attributed to, dispatching `command`
    /// with the exact reviewed command body.
    ///
    /// The approval processd asserts to makod (`Mako-Akteur`), which makes it
    /// an [`Akteur::Freigabe`] naming processd as the relaying service.
    ///
    /// The one definition of „unverändert" the KPI report counts: a decision
    /// is a Freigabe of the entry's rule, unchanged exactly when
    /// the dispatched command and its RFC 8785 canonical body hash to the
    /// stored [`Self::vorschlag_sha256`]. An escalation stored no proposal, so
    /// the answer the person stated is a change.
    ///
    /// [`Akteur::Freigabe`]: mako_engine::envelope::Akteur::Freigabe
    #[must_use]
    pub fn akteur_der_entscheidung(
        &self,
        command: &str,
        body: &serde_json::Value,
        decided_by: &str,
    ) -> mako_engine::envelope::Freigabeauftrag {
        mako_engine::envelope::Freigabeauftrag {
            principal: decided_by.to_owned(),
            vorschlag: self.vorschlag_quelle.clone(),
            unveraendert: self
                .vorschlag_sha256
                .as_deref()
                .is_some_and(|proposed| proposed == vorschlag_sha256(command, body)),
        }
    }

    #[must_use]
    pub fn with_commands(mut self, approve: &str, reject: &str, marktrolle: Option<&str>) -> Self {
        self.approve_command = Some(approve.to_owned());
        self.reject_command = Some(reject.to_owned());
        self.marktrolle = marktrolle.map(ToOwned::to_owned);
        self
    }

    /// Bind the dependent notice and its market deadline to the original approval.
    #[must_use]
    pub fn with_followup(
        mut self,
        command: &str,
        payload: serde_json::Value,
        deadline: OffsetDateTime,
    ) -> Self {
        self.followup_command = Some(command.to_owned());
        self.followup_payload = Some(payload);
        self.followup_deadline = Some(deadline);
        self
    }

    /// Freeze the body the approval dispatches. See [`Self::answer_payload`].
    #[must_use]
    pub fn with_answer_payload(mut self, payload: serde_json::Value) -> Self {
        self.answer_payload = Some(payload);
        self
    }

    /// Freeze what the refusal is addressed by. See [`Self::reject_payload`].
    #[must_use]
    pub fn with_reject_payload(mut self, payload: serde_json::Value) -> Self {
        self.reject_payload = Some(payload);
        self
    }

    /// Record the Entscheidungsbaum the module decided with. See
    /// [`Self::ablehnung_ebd`].
    #[must_use]
    pub fn with_ebd(mut self, ebd: &str) -> Self {
        self.ablehnung_ebd = Some(ebd.to_owned());
        self
    }

    /// A decision where only *rejecting* sends a market message — the refusal
    /// is dispatchable from the queue, the positive answer is not (an ESA
    /// Angebot needs prices the queue does not hold).
    #[must_use]
    pub fn with_reject_command(mut self, reject: &str, marktrolle: Option<&str>) -> Self {
        self.approve_command = None;
        self.reject_command = Some(reject.to_owned());
        self.marktrolle = marktrolle.map(ToOwned::to_owned);
        self
    }

    /// Only approval dispatches a market message, e.g. the equipment offer for REQOTE 35001.
    #[must_use]
    pub fn with_approve_command(mut self, approve: &str, marktrolle: Option<&str>) -> Self {
        self.approve_command = Some(approve.to_owned());
        self.reject_command = None;
        self.marktrolle = marktrolle.map(ToOwned::to_owned);
        self
    }
}

/// SHA-256 (hex) of `{"command": command, "body": body}` in its RFC 8785
/// (JCS) canonical form, so key order and number spelling cannot make an
/// unchanged body look changed.
#[must_use]
pub fn vorschlag_sha256(command: &str, body: &serde_json::Value) -> String {
    use sha2::Digest as _;
    let canonical = serde_jcs::to_string(&serde_json::json!({ "command": command, "body": body }))
        .expect("a JSON value always canonicalises");
    hex::encode(sha2::Sha256::digest(canonical.as_bytes()))
}

/// Every column `map_entry` reads.
const ENTRY_COLUMNS: &str = "id, process_id, request_document, pid, malo_id, grund, status, approve_command, \
                             reject_command, marktrolle, followup_command, followup_payload, followup_deadline, last_dispatch_failure, last_dispatch_failure_reason, \
                             answer_payload, reject_payload, ablehnung_ebd, approved_dispatch, dispatch_due_at, confirmation_accepted_at, \
                             expires_at, created_at, decided_at, decided_by, tenant, \
                             vorschlag_quelle, vorschlag_sha256, gesendet_sha256, tranche_review";

fn map_entry(row: &PgRow) -> Result<ApprovalQueueEntry, sqlx::Error> {
    let status_str: String = row.try_get("status")?;
    let status = status_str
        .parse::<QueueStatus>()
        .map_err(|e| sqlx::Error::ColumnDecode {
            index: "status".into(),
            source: Box::new(std::io::Error::other(e)),
        })?;
    Ok(ApprovalQueueEntry {
        tranche_review: row
            .try_get::<Option<sqlx::types::Json<crate::freigabe::TrancheReview>>, _>(
                "tranche_review",
            )?
            .map(|v| v.0),
        id: row.try_get("id")?,
        process_id: row.try_get("process_id")?,
        request_document: row.try_get("request_document")?,
        pid: row.try_get("pid")?,
        malo_id: row.try_get("malo_id")?,
        grund: row
            .try_get::<sqlx::types::Json<crate::freigabe::ApprovalReason>, _>("grund")?
            .0,
        status,
        approve_command: row.try_get("approve_command")?,
        reject_command: row.try_get("reject_command")?,
        marktrolle: row.try_get("marktrolle")?,
        followup_command: row.try_get("followup_command")?,
        followup_payload: row.try_get("followup_payload")?,
        followup_deadline: row.try_get("followup_deadline")?,
        last_dispatch_failure: row.try_get("last_dispatch_failure")?,
        last_dispatch_failure_reason: row.try_get("last_dispatch_failure_reason")?,
        dispatch_due_at: row.try_get("dispatch_due_at")?,
        confirmation_accepted_at: row.try_get("confirmation_accepted_at")?,
        approved_dispatch: row
            .try_get::<Option<sqlx::types::Json<ApprovedDispatch>>, _>("approved_dispatch")?
            .map(|p| p.0),
        answer_payload: row.try_get("answer_payload")?,
        reject_payload: row.try_get("reject_payload")?,
        ablehnung_ebd: row.try_get("ablehnung_ebd")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
        decided_at: row.try_get("decided_at")?,
        decided_by: row.try_get("decided_by")?,
        tenant: row.try_get("tenant")?,
        vorschlag_quelle: serde_json::from_value(row.try_get("vorschlag_quelle")?).map_err(
            |e| sqlx::Error::ColumnDecode {
                index: "vorschlag_quelle".into(),
                source: Box::new(e),
            },
        )?,
        vorschlag_sha256: row.try_get("vorschlag_sha256")?,
        gesendet_sha256: row.try_get("gesendet_sha256")?,
    })
}

/// What [`PgApprovalQueue::list_page`] selects; every field narrows, none
/// set lists the tenant's whole queue.
#[derive(Debug, Clone, Default)]
pub struct QueueFilter {
    /// Only entries in this status.
    pub status: Option<QueueStatus>,
    /// Only entries answered under this Marktrolle.
    pub marktrolle: Option<String>,
    /// Only the entries of this process.
    pub process_id: Option<Uuid>,
    /// Only the entries on this location.
    pub malo_id: Option<String>,
    /// Only the entries answering this PID.
    pub pid: Option<i32>,
}

/// Where a page of the queue ended: the last entry's place in the order
/// `expires_at`, `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueCursor {
    pub expires_at: OffsetDateTime,
    pub id: Uuid,
}

impl QueueCursor {
    /// The opaque text a caller hands back.
    #[must_use]
    pub fn encode(&self) -> String {
        format!("{}~{}", self.expires_at.unix_timestamp_nanos(), self.id)
    }

    /// Read [`Self::encode`] back; `None` for any other text.
    #[must_use]
    pub fn decode(s: &str) -> Option<Self> {
        let (at, id) = s.split_once('~')?;
        Some(Self {
            expires_at: OffsetDateTime::from_unix_timestamp_nanos(at.parse().ok()?).ok()?,
            id: id.parse().ok()?,
        })
    }
}

/// One page of the queue.
#[derive(Debug)]
pub struct QueuePage {
    pub entries: Vec<ApprovalQueueEntry>,
    /// How many entries the filter selects in all.
    pub gesamt: i64,
    /// Where the next page starts, when there is one.
    pub weiter: Option<QueueCursor>,
}

#[derive(Clone, Debug)]
pub struct PgApprovalQueue {
    pool: PgPool,
}

impl PgApprovalQueue {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Queue `entry` and open its `operator_decision` Klärfall in the same
    /// transaction: a Freigabe and its case are one record, so neither exists
    /// without the other. Redelivery keeps the original decision and its deadline.
    pub async fn enqueue(&self, entry: &ApprovalQueueEntry) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let queued = sqlx::query(
            "INSERT INTO approval_queue (id, process_id, pid, malo_id, grund, status, approve_command, reject_command, marktrolle, followup_command, followup_payload, answer_payload, reject_payload, ablehnung_ebd, expires_at, created_at, tenant, vorschlag_quelle, vorschlag_sha256, followup_deadline, tranche_review, request_document) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22) ON CONFLICT (tenant, process_id, (COALESCE(pid::text || ':' || request_document, ''))) DO NOTHING",
        )
        .bind(entry.id).bind(entry.process_id).bind(entry.pid).bind(&entry.malo_id)
        .bind(sqlx::types::Json(&entry.grund)).bind(entry.status.to_string())
        .bind(&entry.approve_command).bind(&entry.reject_command).bind(&entry.marktrolle)
        .bind(&entry.followup_command).bind(&entry.followup_payload)
        .bind(&entry.answer_payload).bind(&entry.reject_payload)
        .bind(&entry.ablehnung_ebd)
        .bind(entry.expires_at).bind(entry.created_at).bind(&entry.tenant)
        .bind(serde_json::to_value(&entry.vorschlag_quelle).map_err(|e| sqlx::Error::Encode(Box::new(e)))?)
        .bind(entry.proposal_sha256()).bind(entry.followup_deadline).bind(entry.tranche_review.as_ref().map(sqlx::types::Json)).bind(&entry.request_document)
        .execute(&mut *tx).await?
        .rows_affected() == 1;
        if queued {
            crate::klaerfall::open_or_attach(
                &mut *tx,
                &entry.tenant,
                &crate::klaerfall::signal_of_freigabe(entry),
                entry.created_at,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Atomically move a `Pending` entry to `status` and return it.
    ///
    /// The decision must be claimed **before** the market command is dispatched:
    /// dispatch-then-record let two operators deciding at once send both an
    /// einwilligung and an ablehnen (different idempotency keys) while the DB
    /// recorded only one, and let a terminal entry re-trigger a market message.
    /// `Ok(None)` means the entry is gone or no longer Pending.
    ///
    /// `gesendet_sha256` is the fingerprint of what the decision dispatches
    /// ([`vorschlag_sha256`]), `None` for a decision with no market message.
    pub async fn claim(
        &self,
        id: Uuid,
        tenant: &str,
        status: QueueStatus,
        decided_by: &str,
        gesendet_sha256: Option<&str>,
    ) -> Result<Option<ApprovalQueueEntry>, sqlx::Error> {
        self.claim_for_dispatch(id, tenant, status, decided_by, gesendet_sha256, None)
            .await
    }

    pub(crate) async fn claim_for_dispatch(
        &self,
        id: Uuid,
        tenant: &str,
        status: QueueStatus,
        decided_by: &str,
        gesendet_sha256: Option<&str>,
        pending: Option<&ApprovedDispatch>,
    ) -> Result<Option<ApprovalQueueEntry>, sqlx::Error> {
        let opt = sqlx::query(mako_service::sql::dynamic(format!(
            "UPDATE approval_queue SET status = $3, decided_at = now(), decided_by = $4, \
             gesendet_sha256 = $5, approved_dispatch = $6, \
             dispatch_due_at = CASE WHEN $6::jsonb IS NOT NULL THEN now() + interval '1 minute' END \
             WHERE id = $1 AND tenant = $2 AND status = 'Pending' RETURNING {ENTRY_COLUMNS}"
        )))
        .bind(id)
        .bind(tenant)
        .bind(status.to_string())
        .bind(decided_by)
        .bind(gesendet_sha256)
        .bind(pending.map(sqlx::types::Json))
        .fetch_optional(&self.pool)
        .await?;
        opt.map(|r| map_entry(&r)).transpose()
    }

    /// Lease one due delivery. A stopped worker's lease expires in PostgreSQL.
    pub(crate) async fn next_dispatch(
        &self,
        tenant: &str,
    ) -> Result<Option<ApprovalQueueEntry>, sqlx::Error> {
        let row = sqlx::query(
            "UPDATE approval_queue SET dispatch_due_at = now() + interval '1 minute' \
             WHERE tenant = $1 AND id = (SELECT id FROM approval_queue WHERE tenant = $1 \
             AND dispatch_due_at <= now() ORDER BY dispatch_due_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING approval_queue.*"
        ).bind(tenant).fetch_optional(&self.pool).await?;
        row.as_ref().map(map_entry).transpose()
    }

    pub(crate) async fn dispatch_failed(
        &self,
        entry: &ApprovalQueueEntry,
        reason: DeliveryFailure,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE approval_queue SET last_dispatch_failure = now(), last_dispatch_failure_reason = $4 WHERE id = $1 AND tenant = $2 AND dispatch_due_at = $3")
            .bind(entry.id).bind(&entry.tenant).bind(entry.dispatch_due_at).bind(reason).execute(&self.pool).await?;
        Ok(())
    }

    /// A stale worker may have received a reply after its lease was reclaimed.
    pub(crate) async fn answer_dispatched(
        &self,
        entry: &ApprovalQueueEntry,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("UPDATE approval_queue SET confirmation_accepted_at = now(), last_dispatch_failure = NULL, last_dispatch_failure_reason = NULL \
                     WHERE id = $1 AND tenant = $2 AND dispatch_due_at = $3 AND confirmation_accepted_at IS NULL")
            .bind(entry.id).bind(&entry.tenant).bind(entry.dispatch_due_at).execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn notice_dispatched(
        &self,
        entry: &ApprovalQueueEntry,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("UPDATE approval_queue SET dispatch_due_at = NULL, last_dispatch_failure = NULL, last_dispatch_failure_reason = NULL \
                     WHERE id = $1 AND tenant = $2 AND dispatch_due_at = $3 AND confirmation_accepted_at IS NOT NULL")
            .bind(entry.id).bind(&entry.tenant).bind(entry.dispatch_due_at).execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    /// Release a claim taken by [`Self::claim`] so the operator can retry.
    pub async fn unclaim(&self, id: Uuid, tenant: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE approval_queue SET status = 'Pending', decided_at = NULL, decided_by = NULL, \
             gesendet_sha256 = NULL WHERE id = $1 AND tenant = $2 AND approved_dispatch IS NULL",
        )
        .bind(id)
        .bind(tenant)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn expire_stale(&self) -> Result<u64, sqlx::Error> {
        let r = sqlx::query("UPDATE approval_queue SET status = 'Expired', decided_at = now() WHERE status = 'Pending' AND expires_at < now()")
            .execute(&self.pool).await?;
        Ok(r.rows_affected())
    }

    /// Entries of `tenant`, optionally of one `status` and one `marktrolle`,
    /// the **earliest `expires_at` first** — the order an operator has to work
    /// them in, since `expires_at` is the business Antwortfrist less headroom.
    pub async fn list(
        &self,
        tenant: &str,
        status: Option<QueueStatus>,
        marktrolle: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ApprovalQueueEntry>, sqlx::Error> {
        let filter = QueueFilter {
            status,
            marktrolle: marktrolle.map(ToOwned::to_owned),
            ..QueueFilter::default()
        };
        Ok(self.list_page(tenant, &filter, None, limit).await?.entries)
    }

    /// The page of the entries `filter` selects that starts behind `after`,
    /// the earliest `expires_at` first.
    pub async fn list_page(
        &self,
        tenant: &str,
        filter: &QueueFilter,
        after: Option<QueueCursor>,
        limit: u32,
    ) -> Result<QueuePage, sqlx::Error> {
        const SELECTED: &str = "tenant = $1 AND ($2::text IS NULL OR status = $2) \
             AND ($3::text IS NULL OR marktrolle = $3) AND ($4::uuid IS NULL OR process_id = $4) \
             AND ($5::text IS NULL OR malo_id = $5) AND ($6::int IS NULL OR pid = $6)";
        let status = filter.status.map(|s| s.to_string());
        let gesamt: i64 = sqlx::query_scalar(mako_service::sql::dynamic(format!(
            "SELECT count(*) FROM approval_queue WHERE {SELECTED}"
        )))
        .bind(tenant)
        .bind(&status)
        .bind(&filter.marktrolle)
        .bind(filter.process_id)
        .bind(&filter.malo_id)
        .bind(filter.pid)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {ENTRY_COLUMNS} FROM approval_queue WHERE {SELECTED} \
             AND ($7::timestamptz IS NULL OR (expires_at, id) > ($7, $8::uuid)) \
             ORDER BY expires_at ASC, id ASC LIMIT $9"
        )))
        .bind(tenant)
        .bind(&status)
        .bind(&filter.marktrolle)
        .bind(filter.process_id)
        .bind(&filter.malo_id)
        .bind(filter.pid)
        .bind(after.map(|c| c.expires_at))
        .bind(after.map(|c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(&self.pool)
        .await?;
        let mut entries = rows.iter().map(map_entry).collect::<Result<Vec<_>, _>>()?;
        let page = usize::try_from(limit).unwrap_or(usize::MAX);
        let more = entries.len() > page;
        entries.truncate(page);
        let weiter = entries.last().filter(|_| more).map(|e| QueueCursor {
            expires_at: e.expires_at,
            id: e.id,
        });
        Ok(QueuePage {
            entries,
            gesamt,
            weiter,
        })
    }

    pub(crate) async fn for_case(
        &self,
        case_id: Uuid,
        tenant: &str,
    ) -> Result<Option<ApprovalQueueEntry>, sqlx::Error> {
        let row = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {ENTRY_COLUMNS} FROM approval_queue q
             WHERE q.tenant = $2 AND EXISTS (
                 SELECT 1 FROM klaerfaelle k WHERE k.tenant = q.tenant AND k.id = $1
                 AND (k.approval_id = q.id OR (k.approval_id IS NULL
                      AND k.process_id = q.process_id AND q.request_document IS NULL)))"
        )))
        .bind(case_id)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(map_entry).transpose()
    }

    pub async fn find_by_id(
        &self,
        id: Uuid,
        tenant: &str,
    ) -> Result<Option<ApprovalQueueEntry>, sqlx::Error> {
        let opt = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {ENTRY_COLUMNS} FROM approval_queue WHERE id = $1 AND tenant = $2"
        )))
        .bind(id)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        opt.map(|r| map_entry(&r)).transpose()
    }
}

// ── What a decision dispatches ────────────────────────────────────────────────

/// A field `makod` refuses an answer command without, beyond `process_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pflichtfeld {
    /// The delivery point from the original commercial REQOTE.
    QuoteLocation,
    /// Complete reviewed EDIFACT answer from the MSB.
    QuoteDocument,
    /// `malo_id` — the business key of a Marktlokation answer. The queue row's
    /// own `malo_id` column supplies it.
    MaloId,
    /// `melo_id` — the business key of a WiM Messlokation answer.
    MeloId,
    /// One of `malo_id` / `melo_id` / `lokations_id` — the ESA location key.
    Lokation,
    /// `antwort_code` — the EBD Antwortcode of `SG4 STS+E01` / `AJT`.
    Antwortcode,
    /// `bilanzkreis` — the LF's Bilanzkreis on an E/G Zustimmung (Strom
    /// `SG8 SEQ+Z79`, Gas `SG10 CCI+Z19`).
    Bilanzkreis,
    /// `versorgungsart` — `SG10 CCI+Z36` on a Strom 55014.
    Versorgungsart,
    /// `abrechnungsintervall_monate` — `SG6 DTM+Z20` on a Gas 44014, a number.
    Abrechnungsintervall,
    /// The Grundlage nach EnFG on a Strom 55014 — `enfg_grundlage` (`SG8
    /// SEQ+Z75 CCI+Z61`) and, beside `ZF9`, `enfg_grund` (`SG10 CAV`,
    /// Bedingung `[463]`). The operator states both as one [`enfg_fakt`] value.
    Enfg,
}

/// The values an operator states the Grundlage nach EnFG with: `ZG0`, `ZG1`,
/// or `ZF9+<Grund>` for each Grund der Privilegierung — the one shape that
/// cannot name a Grund beside `ZG0`/`ZG1` or leave it out beside `ZF9`.
#[must_use]
pub fn enfg_werte() -> Vec<(String, String)> {
    use mako_markt::commands::{ENFG_GRUNDLAGEN, ENFG_PRIVILEGIERUNGEN, enfg_mit_grund};
    let mut out = Vec::new();
    for (code, text) in ENFG_GRUNDLAGEN {
        if enfg_mit_grund(code) {
            for (grund, grund_text) in ENFG_PRIVILEGIERUNGEN {
                out.push((format!("{code}+{grund}"), format!("{text}: {grund_text}")));
            }
        } else {
            out.push((code.to_owned(), text.to_owned()));
        }
    }
    out
}

/// `(enfg_grundlage, enfg_grund)` of an [`enfg_werte`] value, or `None` when
/// it is none of them.
#[must_use]
pub fn enfg_fakt(wert: &str) -> Option<(String, Option<String>)> {
    enfg_werte()
        .iter()
        .any(|(w, _)| w == wert)
        .then(|| match wert.split_once('+') {
            Some((grundlage, grund)) => (grundlage.to_owned(), Some(grund.to_owned())),
            None => (wert.to_owned(), None),
        })
}

impl Pflichtfeld {
    fn satisfied_by(self, body: &serde_json::Map<String, serde_json::Value>) -> bool {
        let has = |k: &str| {
            body.get(k)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|v| !v.is_empty())
        };
        match self {
            Self::QuoteLocation => has("location_id"),
            Self::QuoteDocument => has("nachricht"),
            Self::MaloId => has("malo_id"),
            Self::MeloId => has("melo_id"),
            Self::Lokation => has("malo_id") || has("melo_id") || has("lokations_id"),
            Self::Antwortcode => has("antwort_code"),
            Self::Bilanzkreis => has("bilanzkreis"),
            Self::Versorgungsart => has("versorgungsart"),
            Self::Abrechnungsintervall => body
                .get("abrechnungsintervall_monate")
                .is_some_and(serde_json::Value::is_u64),
            Self::Enfg => match body
                .get("enfg_grundlage")
                .and_then(serde_json::Value::as_str)
            {
                Some(g) if mako_markt::commands::enfg_mit_grund(g) => has("enfg_grund"),
                Some(g) => !g.is_empty(),
                None => false,
            },
        }
    }

    /// The payload key an operator or the frozen body supplies it under.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::QuoteLocation => "location_id",
            Self::QuoteDocument => "nachricht",
            Self::MaloId => "malo_id",
            Self::MeloId => "melo_id",
            Self::Lokation => "malo_id | melo_id | lokations_id",
            Self::Antwortcode => "antwort_code",
            Self::Bilanzkreis => "bilanzkreis",
            Self::Versorgungsart => "versorgungsart",
            Self::Abrechnungsintervall => "abrechnungsintervall_monate",
            Self::Enfg => "enfg",
        }
    }
}

/// What each command the queue can hold needs in its body — read off the
/// `makod` handler that answers it, which refuses the command with `422`
/// without them.
///
/// A command missing here cannot be decided from the queue: the decision is
/// refused naming the command rather than sent and failed in `makod`.
/// `cargo xtask check-approval-commands` refuses an enqueue site naming a
/// command this table does not hold.
pub const ANSWER_CONTRACTS: &[(&str, &[Pflichtfeld])] = {
    use Pflichtfeld::{
        Abrechnungsintervall, Antwortcode, Bilanzkreis, Enfg, Lokation, MaloId, MeloId,
        Versorgungsart,
    };
    use mako_markt::commands as c;
    const MALO_CODE: &[Pflichtfeld] = &[MaloId, Antwortcode];
    &[
        // NB answers to an Anmeldung / Abmeldung (`dispatch_supplier_change_antwort`,
        // `dispatch_geli_gas_antwort`).
        (c::GPKE_LIEFERBEGINN_BESTAETIGEN, MALO_CODE),
        (c::GPKE_LIEFERBEGINN_ABLEHNEN, MALO_CODE),
        (c::GPKE_LIEFERENDE_BESTAETIGEN, MALO_CODE),
        (c::GPKE_LIEFERENDE_ABLEHNEN, MALO_CODE),
        (c::GELI_LIEFERBEGINN_BESTAETIGEN, MALO_CODE),
        (c::GELI_LIEFERBEGINN_ABLEHNEN, MALO_CODE),
        (c::GELI_LIEFERENDE_BESTAETIGEN, MALO_CODE),
        (c::GELI_LIEFERENDE_ABLEHNEN, MALO_CODE),
        // LF answers (`extract_lf_antwort` / `dispatch_geli_lf_antwort`).
        (c::GPKE_NB_LIEFERENDE_BESTAETIGEN, MALO_CODE),
        (c::GPKE_NB_LIEFERENDE_ABLEHNEN, MALO_CODE),
        (c::GPKE_BEENDIGUNG_ZUORDNUNG_BESTAETIGEN, MALO_CODE),
        (c::GPKE_BEENDIGUNG_ZUORDNUNG_ABLEHNEN, MALO_CODE),
        (c::GPKE_KUENDIGUNG_BESTAETIGEN, MALO_CODE),
        (c::GPKE_KUENDIGUNG_ABLEHNEN, MALO_CODE),
        (c::GPKE_ZUORDNUNG_LF_BESTAETIGEN, MALO_CODE),
        (c::GPKE_ZUORDNUNG_LF_ABLEHNEN, MALO_CODE),
        (c::GELI_NB_LIEFERENDE_BESTAETIGEN, MALO_CODE),
        (c::GELI_NB_LIEFERENDE_ABLEHNEN, MALO_CODE),
        (c::GELI_BEENDIGUNG_ZUORDNUNG_BESTAETIGEN, MALO_CODE),
        (c::GELI_BEENDIGUNG_ZUORDNUNG_ABLEHNEN, MALO_CODE),
        (c::GELI_KUENDIGUNG_BESTAETIGEN, MALO_CODE),
        (c::GELI_KUENDIGUNG_ABLEHNEN, MALO_CODE),
        // A 44014 states the LF's Bilanzkreis and Abrechnungsintervall (UTILMD
        // AHB Gas 1.2 Kap. 5.9, Muss), and `geli.eog.bestaetigen` refuses it
        // without either.
        (
            c::GELI_EOG_BESTAETIGEN,
            &[MaloId, Antwortcode, Bilanzkreis, Abrechnungsintervall],
        ),
        (c::GELI_EOG_ABLEHNEN, MALO_CODE),
        // `dispatch_gpke_eog_antwort` reads the cluster from the command; a
        // 55014 states the Versorgungsart, the Bilanzkreis and the Grundlage
        // nach EnFG (UTILMD AHB Strom 2.2 Kap. 8.6, S. 129, 136, 138).
        (
            c::GPKE_EOG_BESTAETIGEN,
            &[MaloId, Versorgungsart, Bilanzkreis, Enfg],
        ),
        (c::GPKE_EOG_ABLEHNEN, MALO_CODE),
        // WiM MSB-Wechsel (`dispatch_wim_antwort`): the code defaults from the
        // process's own Entscheidungsbaum.
        (c::WIM_GERAETEWECHSEL_BESTAETIGEN, &[MeloId]),
        (c::WIM_GERAETEWECHSEL_ABLEHNEN, &[MeloId]),
        (
            c::WIM_PREISANFRAGE_ANGEBOT_SENDEN,
            &[Pflichtfeld::QuoteLocation, Pflichtfeld::QuoteDocument],
        ),
        (
            c::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
            &[Pflichtfeld::QuoteLocation, Pflichtfeld::QuoteDocument],
        ),
        // ESA Wertebestellung (`extract_esa_location`, `esa_antwort_code`).
        // `anbieten` is not here: the Angebot needs `preise` and `obis`
        // (QUOTES AHB 1.1a Kap. 4.3, Muss), which no queue entry holds.
        (
            c::WIM_WERTEBESTELLUNG_ANFRAGE_ABLEHNEN,
            &[Lokation, Antwortcode],
        ),
        (
            c::WIM_WERTEBESTELLUNG_BESTELLUNG_BEANTWORTEN,
            &[Lokation, Antwortcode],
        ),
        (
            c::WIM_WERTEBESTELLUNG_ABBESTELLUNG_BEANTWORTEN,
            &[Lokation, Antwortcode],
        ),
        (
            c::WIM_WERTEBESTELLUNG_STORNIERUNG_BEANTWORTEN,
            &[Lokation, Antwortcode],
        ),
    ]
};

/// The facts — [`Pflichtfeld::MeloId`], [`Pflichtfeld::Bilanzkreis`], [`Pflichtfeld::Versorgungsart`],
/// [`Pflichtfeld::Abrechnungsintervall`], [`Pflichtfeld::Enfg`] — `command`
/// needs that `frozen` does not hold: what the operator states on the decision,
/// beside the code.
#[must_use]
pub fn fehlende_fakten(command: &str, frozen: Option<&serde_json::Value>) -> Vec<&'static str> {
    let empty = serde_json::Map::new();
    let body = frozen
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty);
    answer_contract(command)
        .unwrap_or_default()
        .iter()
        .filter(|f| {
            matches!(
                f,
                Pflichtfeld::QuoteDocument
                    | Pflichtfeld::MeloId
                    | Pflichtfeld::Bilanzkreis
                    | Pflichtfeld::Versorgungsart
                    | Pflichtfeld::Abrechnungsintervall
                    | Pflichtfeld::Enfg
            ) && !f.satisfied_by(body)
        })
        .map(|f| f.key())
        .chain(
            body.get(VORJAHRESVERBRAUCH)
                .is_some_and(serde_json::Value::is_null)
                .then_some(VORJAHRESVERBRAUCH),
        )
        .collect()
}

/// The Bestätigung of an MSB-Wechsel order that carries the sender's record of
/// the Messlokation ([`mako_wim::geraetewechsel::antwort_traegt_stammdaten`]);
/// a Bestätigung Ende MSB carries none.
#[must_use]
pub(crate) fn requires_assignment_data(pid: i32, command: &str) -> bool {
    use mako_wim::geraetewechsel::{antwort_pid_for, antwort_traegt_stammdaten};
    command == mako_markt::commands::WIM_GERAETEWECHSEL_BESTAETIGEN
        && u32::try_from(pid)
            .ok()
            .and_then(|pid| antwort_pid_for(pid, true))
            .is_some_and(antwort_traegt_stammdaten)
}

/// The fields `command` needs, or `None` when the queue holds no contract for it.
#[must_use]
pub fn answer_contract(command: &str) -> Option<&'static [Pflichtfeld]> {
    ANSWER_CONTRACTS
        .iter()
        .find(|(c, _)| *c == command)
        .map(|(_, f)| *f)
}

/// The answer an operator states on approve or reject.
///
/// Every field is optional because a held Accept carries its answer already;
/// an escalated decision does not, and is refused without the ones its command
/// needs.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[serde(deny_unknown_fields)]
pub struct OperatorAnswer {
    /// Complete commercial QUOTES offer or IFTSTA refusal, from UNH through UNT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nachricht: Option<String>,
    /// The EBD Antwortcode (`SG4 STS+E01` / `AJT`).
    #[serde(default)]
    pub antwort_code: Option<String>,
    /// The Entscheidungsbaum the code is resolved in (`E_0622`, …).
    #[serde(default)]
    pub antwort_tree: Option<String>,
    /// The Codeliste DE 1131 written on the wire, where the MIG carries one.
    #[serde(default)]
    pub antwort_codeliste: Option<String>,
    /// `FTX+ACB` Erläuterung.
    #[serde(default)]
    pub bemerkung: Option<String>,
    /// The Vorjahresverbrauch in kWh a Bestätigung Kündigung states (`SG9
    /// QTY+Z09`) — a Strom 55017 of a verbrauchende Marktlokation, every Gas
    /// 44017 — where the entry lists `vorjahresverbrauch_kwh` among the facts
    /// it still needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vorjahresverbrauch_kwh: Option<u64>,
    /// The Bilanzkreis an E/G Zustimmung names, where the entry's own facts
    /// did not resolve one.
    #[serde(default)]
    pub bilanzkreis: Option<String>,
    /// `SG10 CCI+Z36` on a Strom 55014 — `ZC9`, `ZD0` or `ZE3`.
    #[serde(default)]
    pub versorgungsart: Option<String>,
    /// `SG6 DTM+Z20` on a Gas 44014 — 1, 3, 6 or 12.
    #[serde(default)]
    pub abrechnungsintervall_monate: Option<u8>,
    /// The Grundlage nach EnFG on a Strom 55014 — `ZG0`, `ZG1` or
    /// `ZF9+<Grund der Privilegierung>` ([`enfg_werte`]).
    #[serde(default)]
    pub enfg: Option<String>,
    /// The sender's record of the Messlokation on the Bestätigung of a
    /// Kündigung, an Anmeldung or a Verpflichtungsanfrage MSB.
    #[serde(default)]
    #[schemars(with = "Option<std::collections::BTreeMap<String, serde_json::Value>>")]
    #[schema(value_type = Option<Object>)]
    pub stammdaten: Option<mako_engine::payload::Stammdaten>,
    /// The Messlokation an MSB-Wechsel answer is about, where the order named
    /// only the Gerät or an address and the entry lists `melo_id` among the
    /// facts it still needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub melo_id: Option<String>,
    /// The end of supply an Ablehnung Kündigung says is already confirmed,
    /// `YYYY-MM-DD` (`SG4 DTM+Z05` / `DTM+Z06`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bestaetigtes_ende: Option<String>,
    /// Whom that end was confirmed to: `kunde` or `lieferant`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bestaetigt_gegenueber: Option<String>,
    /// The date an MSB-Wechsel answer under `Z01`, `Z12` or `Z14` names, or
    /// the date a refused Kündigung could still be given to, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abweichender_termin: Option<String>,
    /// The contract's Kündigungsfrist a Kündigung refused for
    /// Vertragsbindung states: `ZZRB` (`03MQ`). On a Kündigung MSB a Frist
    /// ending in `T` adds the day it runs to (`03MT+0930`); on a supply
    /// contract that day is `abweichender_termin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kuendigungsfrist: Option<String>,
    /// The `body_sha256` of the body the person was shown
    /// (`rehearse_decision`); the decision is refused 412 when the body it
    /// would dispatch is another. Never part of the dispatched body.
    #[serde(default)]
    pub body_sha256: Option<String>,
}

/// Why a decision cannot be dispatched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionRefusal {
    /// A joint notice must retain every incumbent’s individual share.
    TrancheInformationUnresolved,
    /// The queue holds no contract for the command.
    UnknownCommand(String),
    /// The answer is frozen; the operator may approve it as shown, not edit it.
    AnswerFrozen,
    /// Fields the command needs are missing from the body.
    Missing {
        /// The command.
        command: String,
        /// What is missing.
        fields: Vec<&'static str>,
    },
    /// The stated `antwort_tree` is not the tree this decision answers from.
    WrongTree {
        /// What the operator stated.
        stated: String,
        /// The tree the entry was decided in, for this direction.
        expected: String,
    },
    /// The stated Antwortcode is not in the tree's cluster for this decision —
    /// a refusal with a Zustimmungscode, or a code the tree does not publish.
    CodeOutsideTree {
        /// The stated code.
        code: String,
        /// The tree it was checked in.
        ebd: String,
        /// The cluster the decision requires.
        cluster: &'static str,
    },
    /// A fact stated for a command that does not carry it.
    FactNotTaken {
        /// The command.
        command: String,
        /// The fact.
        field: &'static str,
    },
    /// A stated fact outside the values its segment admits.
    InvalidFact {
        /// The fact.
        field: &'static str,
        /// What was stated.
        value: String,
        /// What the segment admits, and where that is published.
        admitted: &'static str,
    },
}

impl std::fmt::Display for DecisionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TrancheInformationUnresolved => f.write_str(
                "the joint 55036 requires each incumbent’s own share; no published encoding is available",
            ),
            Self::UnknownCommand(c) => write!(
                f,
                "the approval queue holds no answer contract for {c:?}; it cannot be decided here"
            ),
            Self::AnswerFrozen => {
                f.write_str("this entry's answer was frozen when it was queued; decide it as shown")
            }
            Self::Missing { command, fields } => write!(
                f,
                "{command} needs {} — state it on the decision",
                fields.join(", ")
            ),
            Self::WrongTree { stated, expected } => write!(
                f,
                "antwort_tree {stated:?} is not the Entscheidungsbaum this decision answers \
                 from; state a code of {expected}"
            ),
            Self::CodeOutsideTree { code, ebd, cluster } => write!(
                f,
                "Antwortcode {code:?} is not in the {cluster}-Cluster of {ebd} — a code means \
                 something only inside its tree"
            ),
            Self::FactNotTaken { command, field } => {
                write!(
                    f,
                    "{command} carries no {field}; leave it off this decision"
                )
            }
            Self::InvalidFact {
                field,
                value,
                admitted,
            } => write!(f, "{field} {value:?} is not admitted: {admitted}"),
        }
    }
}

/// `vorjahresverbrauch_kwh` — the Vorjahresverbrauch a Bestätigung Kündigung
/// states (`SG9 QTY+Z09`): a Strom 55017 of a verbrauchende Marktlokation
/// (UTILMD AHB Strom 2.2 Kap. 8.1, Bedingung `[480]`) and every Gas 44017
/// (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–34). A `null` under this key in a
/// frozen body marks the figure owed: the operator states it on the decision.
pub const VORJAHRESVERBRAUCH: &str = "vorjahresverbrauch_kwh";

/// Whether the command accepts an operator note separate from its market answer.
#[must_use]
pub(crate) fn accepts_note(command: &str) -> bool {
    use mako_markt::commands as c;
    !matches!(
        command,
        c::WIM_PREISANFRAGE_ANGEBOT_SENDEN
            | c::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN
            | c::WIM_WERTEBESTELLUNG_ANFRAGE_ABLEHNEN
            // The 55014 lists no `FTX+ACB`; the 55015 carries it beside `A99`
            // ([`eog_bemerkung`]).
            | c::GPKE_EOG_BESTAETIGEN
    )
}

fn device_answer(command: &str) -> bool {
    use mako_markt::commands as c;
    matches!(
        command,
        c::WIM_GERAETEWECHSEL_BESTAETIGEN | c::WIM_GERAETEWECHSEL_ABLEHNEN
    )
}

/// The body `command` is dispatched with when an operator decides `entry`.
///
/// `frozen` is the entry's [`ApprovalQueueEntry::answer_payload`] or
/// [`ApprovalQueueEntry::reject_payload`]; the operator's answer fills what it
/// leaves open and is refused where it would replace a frozen field, so what
/// is approved is what was shown. The row's `malo_id` is the business key
/// where the command takes one.
///
/// # Errors
///
/// A [`DecisionRefusal`] naming what the command still needs.
pub fn decision_body(
    entry: &ApprovalQueueEntry,
    command: &str,
    frozen: Option<&serde_json::Value>,
    operator: &OperatorAnswer,
) -> Result<serde_json::Value, DecisionRefusal> {
    let contract =
        answer_contract(command).ok_or_else(|| DecisionRefusal::UnknownCommand(command.into()))?;
    let mut body = match frozen {
        Some(serde_json::Value::Object(m)) => m.clone(),
        _ => serde_json::Map::new(),
    };
    if let Some(master) = &operator.stammdaten {
        if !requires_assignment_data(entry.pid, command) {
            return Err(DecisionRefusal::FactNotTaken {
                command: command.into(),
                field: "stammdaten",
            });
        }
        if master.is_empty() {
            return Err(DecisionRefusal::Missing {
                command: command.into(),
                fields: vec!["stammdaten"],
            });
        }
        if body.contains_key("stammdaten") {
            return Err(DecisionRefusal::AnswerFrozen);
        }
        body.insert("stammdaten".into(), serde_json::json!(master));
    }
    if requires_assignment_data(entry.pid, command)
        && !body
            .get("stammdaten")
            .is_some_and(serde_json::Value::is_object)
    {
        return Err(DecisionRefusal::Missing {
            command: command.into(),
            fields: vec!["stammdaten"],
        });
    }
    for (key, value) in [
        ("antwort_code", &operator.antwort_code),
        ("antwort_tree", &operator.antwort_tree),
        ("antwort_codeliste", &operator.antwort_codeliste),
        ("bemerkung", &operator.bemerkung),
    ] {
        let Some(value) = value.as_ref().filter(|v| !v.is_empty()) else {
            continue;
        };
        if contract.contains(&Pflichtfeld::QuoteDocument)
            || device_answer(command) && matches!(key, "antwort_tree" | "antwort_codeliste")
            || key == "bemerkung" && !accepts_note(command)
        {
            return Err(DecisionRefusal::FactNotTaken {
                command: command.into(),
                field: key,
            });
        }
        // What was frozen is what is decided: a stated field may fill a gap,
        // never replace the answer the operator was shown.
        if body.contains_key(key)
            || device_answer(command) && key == "antwort_code" && body.contains_key("antwortcode")
        {
            return Err(DecisionRefusal::AnswerFrozen);
        }
        body.insert(key.to_owned(), serde_json::Value::String(value.clone()));
    }
    vertragsangaben(entry, command, &mut body, operator)?;
    // The facts an E/G Zustimmung states beside its code, where the entry's
    // own did not resolve: each only on a command that carries it, never over
    // a frozen one, and only a value its segment admits.
    let fakten = [
        (
            Pflichtfeld::QuoteDocument,
            operator
                .nachricht
                .as_ref()
                .filter(|v| !v.trim().is_empty())
                .cloned()
                .map(serde_json::Value::String),
        ),
        (
            Pflichtfeld::MeloId,
            match operator
                .melo_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                Some(id) if id.parse::<mako_markt::domain::MeloId>().is_err() => {
                    return Err(DecisionRefusal::InvalidFact {
                        field: "melo_id",
                        value: id.to_owned(),
                        admitted: "a Messlokations-ID, 33 characters",
                    });
                }
                other => other.map(|id| serde_json::Value::String(id.to_owned())),
            },
        ),
        (
            Pflichtfeld::Bilanzkreis,
            operator
                .bilanzkreis
                .clone()
                .filter(|v| !v.is_empty())
                .map(serde_json::Value::String),
        ),
        (
            Pflichtfeld::Versorgungsart,
            match operator.versorgungsart.as_deref().filter(|v| !v.is_empty()) {
                Some(code) if mako_gpke::Versorgungsart::from_code(code).is_none() => {
                    return Err(DecisionRefusal::InvalidFact {
                        field: "versorgungsart",
                        value: code.to_owned(),
                        admitted: "ZC9, ZD0 or ZE3 (SG10 CCI+Z36, DE 7037)",
                    });
                }
                other => other.map(|c| serde_json::Value::String(c.to_owned())),
            },
        ),
        (
            Pflichtfeld::Abrechnungsintervall,
            match operator.abrechnungsintervall_monate {
                Some(n) if !mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE.contains(&n) => {
                    return Err(DecisionRefusal::InvalidFact {
                        field: "abrechnungsintervall_monate",
                        value: n.to_string(),
                        admitted: "1, 3, 6 or 12 (SG6 DTM+Z20, UTILMD MIG Gas G1.2 S. 55)",
                    });
                }
                other => other.map(|n| serde_json::json!(n)),
            },
        ),
    ];
    // The Grundlage nach EnFG goes out as two keys: `enfg_grundlage` and,
    // beside `ZF9`, `enfg_grund`.
    if let Some(wert) = operator.enfg.as_deref().filter(|v| !v.is_empty()) {
        let Some((grundlage, grund)) = enfg_fakt(wert) else {
            return Err(DecisionRefusal::InvalidFact {
                field: "enfg",
                value: wert.to_owned(),
                admitted: "ZG0, ZG1 or ZF9+<ZU5…ZV3> (SG8 SEQ+Z75 CCI+Z61 and, beside ZF9, \
                           SG10 CAV [463])",
            });
        };
        if !contract.contains(&Pflichtfeld::Enfg) {
            return Err(DecisionRefusal::FactNotTaken {
                command: command.to_owned(),
                field: Pflichtfeld::Enfg.key(),
            });
        }
        if body.contains_key("enfg_grundlage") || body.contains_key("enfg_grund") {
            return Err(DecisionRefusal::AnswerFrozen);
        }
        body.insert(
            "enfg_grundlage".into(),
            serde_json::Value::String(grundlage),
        );
        if let Some(grund) = grund {
            body.insert("enfg_grund".into(), serde_json::Value::String(grund));
        }
    }
    for (feld, value) in fakten {
        let Some(value) = value else { continue };
        if !contract.contains(&feld) {
            return Err(DecisionRefusal::FactNotTaken {
                command: command.to_owned(),
                field: feld.key(),
            });
        }
        if body.contains_key(feld.key()) {
            return Err(DecisionRefusal::AnswerFrozen);
        }
        body.insert(feld.key().to_owned(), value);
    }
    // The operator's Erläuterung is the Begründung of a refusal that carries
    // no Antwortcode; beside a code it rides as `bemerkung`.
    if !device_answer(command)
        && !body.contains_key("antwort_code")
        && let Some(text) = operator.bemerkung.as_ref().filter(|t| !t.is_empty())
    {
        body.entry("reason")
            .or_insert_with(|| serde_json::Value::String(text.clone()));
    }
    body.insert("process_id".into(), serde_json::json!(entry.process_id));
    if let Some(malo) = entry.command_malo_id(command).filter(|m| !m.is_empty()) {
        body.entry("malo_id")
            .or_insert_with(|| serde_json::Value::String(malo));
    }
    // A figure owed is stated here, and only where the body owes it.
    match (
        body.get(VORJAHRESVERBRAUCH),
        operator.vorjahresverbrauch_kwh,
    ) {
        (Some(serde_json::Value::Null), Some(kwh)) => {
            body.insert(VORJAHRESVERBRAUCH.to_owned(), serde_json::json!(kwh));
        }
        (Some(serde_json::Value::Null), None) => {
            return Err(DecisionRefusal::Missing {
                command: command.to_owned(),
                fields: vec![VORJAHRESVERBRAUCH],
            });
        }
        (Some(_), Some(_)) => return Err(DecisionRefusal::AnswerFrozen),
        (None, Some(_)) => {
            return Err(DecisionRefusal::FactNotTaken {
                command: command.to_owned(),
                field: VORJAHRESVERBRAUCH,
            });
        }
        _ => {}
    }
    eog_bemerkung(command, &body)?;
    let missing: Vec<&'static str> = contract
        .iter()
        .filter(|f| !f.satisfied_by(&body))
        .map(|f| f.key())
        .collect();
    if !missing.is_empty() {
        return Err(DecisionRefusal::Missing {
            command: command.to_owned(),
            fields: missing,
        });
    }
    Ok(serde_json::Value::Object(body))
}

/// The facts an MSB-Wechsel answer or an Ablehnung Kündigung under `code`
/// states beside it, by the rules makod holds the answer to.
#[must_use]
pub(crate) fn fakten_zum_code(pid: i32, command: &str, code: &str) -> Vec<&'static str> {
    use mako_wim::geraetewechsel::{antwort_nennt_frist, antwort_nennt_termin};
    let mut fakten = Vec::new();
    if device_answer(command) {
        if antwort_nennt_termin(code) {
            fakten.push("abweichender_termin");
        }
        if u32::try_from(pid).is_ok_and(|pid| antwort_nennt_frist(pid, code)) {
            fakten.push("kuendigungsfrist");
        }
    }
    if ablehnung_kuendigung(command) {
        fakten.extend(Kuendigungsangaben::pflicht(
            u32::try_from(pid).unwrap_or_default(),
            code,
        ));
    }
    fakten
}

/// Whether `command` refuses a Kündigung of a supply contract.
pub(crate) fn ablehnung_kuendigung(command: &str) -> bool {
    use mako_markt::commands as c;
    matches!(
        command,
        c::GPKE_KUENDIGUNG_ABLEHNEN | c::GELI_KUENDIGUNG_ABLEHNEN
    )
}

/// The dates and the Kündigungsfrist an answer states of its contract: owed exactly
/// where [`fakten_zum_code`] lists them, never over a frozen one.
fn vertragsangaben(
    entry: &ApprovalQueueEntry,
    command: &str,
    body: &mut serde_json::Map<String, serde_json::Value>,
    operator: &OperatorAnswer,
) -> Result<(), DecisionRefusal> {
    let code = ["antwort_code", "antwortcode"]
        .iter()
        .find_map(|k| body.get(*k).and_then(|v| v.as_str()))
        .unwrap_or_default()
        .to_owned();
    let code = code.as_str();
    let geschuldet = fakten_zum_code(entry.pid, command, code);
    let mut fehlend = Vec::new();
    for (field, stated) in [
        ("bestaetigtes_ende", &operator.bestaetigtes_ende),
        ("bestaetigt_gegenueber", &operator.bestaetigt_gegenueber),
        ("abweichender_termin", &operator.abweichender_termin),
        ("kuendigungsfrist", &operator.kuendigungsfrist),
    ] {
        let stated = stated.as_deref().map(str::trim).filter(|v| !v.is_empty());
        match (
            geschuldet.contains(&field),
            body.contains_key(field),
            stated,
        ) {
            (_, true, Some(_)) => return Err(DecisionRefusal::AnswerFrozen),
            (false, _, Some(_)) => {
                return Err(DecisionRefusal::FactNotTaken {
                    command: command.to_owned(),
                    field,
                });
            }
            (true, false, None) => fehlend.push(field),
            (true, false, Some(value)) if field == "bestaetigt_gegenueber" => {
                if !matches!(value, "kunde" | "lieferant") {
                    return Err(DecisionRefusal::InvalidFact {
                        field,
                        value: value.to_owned(),
                        admitted: "kunde (SG4 DTM+Z05) or lieferant (SG4 DTM+Z06)",
                    });
                }
                body.insert(field.to_owned(), serde_json::json!(value));
            }
            // A Frist to a Termin runs to the `abweichender_termin` here.
            (true, false, Some(value))
                if field == "kuendigungsfrist" && ablehnung_kuendigung(command) =>
            {
                if mako_engine::payload::Kuendigungsfrist::try_from(value.to_owned()).is_err() {
                    return Err(DecisionRefusal::InvalidFact {
                        field,
                        value: value.to_owned(),
                        admitted: "ZZRB such as 03MQ (SG4 DTM+Z01)",
                    });
                }
                body.insert(field.to_owned(), serde_json::json!(value));
            }
            (true, false, Some(value)) if field == "kuendigungsfrist" => {
                let Some((frist, termin)) = kuendigungsfrist(value) else {
                    return Err(DecisionRefusal::InvalidFact {
                        field,
                        value: value.to_owned(),
                        admitted: "ZZRB such as 03MQ, or 03MT+0930 where the Frist runs to a day \
                                   (SG4 DTM+Z01 and DTM+Z10)",
                    });
                };
                body.insert(field.to_owned(), serde_json::json!(frist));
                if let Some(termin) = termin {
                    body.insert("kuendigungstermin".to_owned(), serde_json::json!(termin));
                }
            }
            (true, false, Some(value)) => {
                if time::Date::parse(
                    value,
                    time::macros::format_description!("[year]-[month]-[day]"),
                )
                .is_err()
                {
                    return Err(DecisionRefusal::InvalidFact {
                        field,
                        value: value.to_owned(),
                        admitted: "a calendar day, YYYY-MM-DD",
                    });
                }
                body.insert(field.to_owned(), serde_json::json!(value));
            }
            _ => {}
        }
    }
    if !fehlend.is_empty() {
        return Err(DecisionRefusal::Missing {
            command: command.to_owned(),
            fields: fehlend,
        });
    }
    // Every fact is present and well formed, so what `pruefe` still refuses is
    // the date a Frist to the end of a month cannot end on.
    if ablehnung_kuendigung(command)
        && let Ok(angaben) = serde_json::from_value::<Kuendigungsangaben>(body.clone().into())
        && let Some(termin) = angaben.abweichender_termin
        && angaben
            .pruefe(u32::try_from(entry.pid).unwrap_or_default(), code)
            .is_err()
    {
        return Err(DecisionRefusal::InvalidFact {
            field: "abweichender_termin",
            value: termin.to_string(),
            admitted: "the first of a month, beside a Kündigungsfrist to the end of a month, \
                       quarter, half-year or year (UTILMD AHB Strom 2.2 Kap. 8.1, [85]/[87])",
        });
    }
    Ok(())
}

/// `03MQ` or `03MT+0930` as the Frist and the day it runs to; `None` where
/// either is malformed or a Frist ending in `T` names no day, or any other one.
fn kuendigungsfrist(
    value: &str,
) -> Option<(
    mako_engine::payload::Kuendigungsfrist,
    Option<mako_engine::payload::Kuendigungstermin>,
)> {
    use mako_engine::payload::{Kuendigungsfrist, Kuendigungstermin};
    let (frist, termin) = match value.split_once('+') {
        Some((f, t)) => (f, Some(Kuendigungstermin::try_from(t.to_owned()).ok()?)),
        None => (value, None),
    };
    let frist = Kuendigungsfrist::try_from(frist.to_owned()).ok()?;
    (frist.nennt_termin() == termin.is_some()).then_some((frist, termin))
}

/// The 55015 carries `SG4 FTX+ACB` exactly beside `A99` „Sonstiges" — „Muss
/// [48] Wenn in dieser SG4 das STS+E01++A99 … vorhanden" (UTILMD AHB Strom 2.2
/// Kap. 8.6, S. 127) — so the queue asks for the note there and refuses it
/// beside any other code, before makod would.
fn eog_bemerkung(
    command: &str,
    body: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), DecisionRefusal> {
    if command != mako_markt::commands::GPKE_EOG_ABLEHNEN {
        return Ok(());
    }
    let Some(code) = body.get("antwort_code").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let note = body
        .get("bemerkung")
        .and_then(|v| v.as_str())
        .is_some_and(|t| !t.trim().is_empty());
    match (code == "A99", note) {
        (true, false) => Err(DecisionRefusal::Missing {
            command: command.to_owned(),
            fields: vec!["bemerkung"],
        }),
        (false, true) => Err(DecisionRefusal::FactNotTaken {
            command: command.to_owned(),
            field: "bemerkung",
        }),
        _ => Ok(()),
    }
}

/// Check the Antwortcode an operator states against the tree `entry` was
/// decided in ([`ApprovalQueueEntry::ablehnung_ebd`]).
///
/// The code must sit in the cluster of the answer the decision dispatches:
///
/// | Entry | Decision | Cluster |
/// |---|---|---|
/// | escalated | approve | Zustimmung |
/// | escalated | reject | Ablehnung |
/// | held | reject | the **other** cluster than the held answer's — rejecting a held answer overrides it (the LF and ESA queues dispatch the opposite command) |
///
/// A held answer's approval is frozen, and `decision_body` already refuses
/// a code stated on it. A Zustimmung is drawn from the tree the Bestätigung
/// comes from — the same tree, or for a Vorprüfung the tree it hands over to
/// ([`mako_pruefung::codes::zustimmung_tree_of`]); an Ablehnung from the
/// recorded tree itself.
///
/// Each answer is restricted to one cluster — ORDRSP AHB 1.1b Kap. 4.15
/// conditions \[17\]/\[18\]: the code „muss im EBD dem Cluster Zustimmung /
/// Ablehnung zugeordnet sein"; the UTILMD side is set out in
/// [`mako_pruefung::codes`] — and `makod` derives the answer PID from the
/// code's cluster, so a code of the wrong cluster would send the other answer.
///
/// Nothing is checked where the entry recorded no tree (an answer that carries
/// no EBD code), the operator states no code, or the held answer's cluster
/// cannot be read.
///
/// # Errors
///
/// [`DecisionRefusal::WrongTree`] or [`DecisionRefusal::CodeOutsideTree`].
pub fn check_operator_code(
    entry: &ApprovalQueueEntry,
    approve: bool,
    operator: &OperatorAnswer,
) -> Result<(), DecisionRefusal> {
    use mako_pruefung::codes::codes_im_cluster;
    let Some(code) = operator.antwort_code.as_deref().filter(|c| !c.is_empty()) else {
        return Ok(());
    };
    let Some((tree, cluster)) = crate::freigabe::erwarteter_code(entry, approve) else {
        return Ok(());
    };
    if let Some(stated) = operator.antwort_tree.as_deref().filter(|t| !t.is_empty())
        && stated != tree
    {
        return Err(DecisionRefusal::WrongTree {
            stated: stated.to_owned(),
            expected: tree.to_owned(),
        });
    }
    if codes_im_cluster(tree, cluster).any(|c| c.code == code) {
        Ok(())
    } else {
        Err(DecisionRefusal::CodeOutsideTree {
            code: code.to_owned(),
            ebd: tree.to_owned(),
            cluster: cluster.label(),
        })
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    #[test]
    fn handoff_failures_follow_the_transport_result() {
        use mako_markt::error::MdmError;
        for (error, expected) in [
            (
                MdmError::MakodDelivery { status: None },
                DeliveryFailure::ServiceUnavailable,
            ),
            (
                MdmError::MakodDelivery { status: Some(429) },
                DeliveryFailure::ServiceUnavailable,
            ),
            (
                MdmError::MakodDelivery { status: Some(422) },
                DeliveryFailure::CommandRefused,
            ),
            (
                MdmError::MakodSync("503".into()),
                DeliveryFailure::HandoffUnconfirmed,
            ),
        ] {
            assert_eq!(DeliveryFailure::from_error(&error.into()), expected);
        }
    }

    fn entry(approve: &str, reject: &str) -> ApprovalQueueEntry {
        ApprovalQueueEntry::pending(
            Uuid::nil(),
            55001,
            Some("51238696012".into()),
            crate::freigabe::ApprovalReasonCode::AcceptHeld.into(),
            OffsetDateTime::now_utc(),
            "t".into(),
            "test-regel",
        )
        .with_commands(approve, reject, Some("NB"))
    }

    #[test]
    fn a_confirmation_carrying_the_senders_record_needs_it_and_nothing_else_takes_it() {
        use mako_markt::commands::{
            WIM_GERAETEWECHSEL_ABLEHNEN as REJECT, WIM_GERAETEWECHSEL_BESTAETIGEN as CONFIRM,
        };
        let mut row = entry(CONFIRM, REJECT);
        row.pid = 55168;
        row.malo_id = Some("51238696012".into());
        let note = OperatorAnswer {
            bemerkung: Some("Prüfung".into()),
            ..OperatorAnswer::default()
        };
        let address = serde_json::json!({"melo_id":"DE0001000001234567890000000000001"});
        let body = decision_body(&row, REJECT, Some(&address), &note).unwrap();
        assert_eq!(body["bemerkung"], "Prüfung");
        assert!(body.get("reason").is_none() && body.get("malo_id").is_none());
        let frozen = serde_json::json!({"process_id":row.process_id,"melo_id":"DE0001000001234567890000000000001"});
        let view = crate::freigabe::Freigabe::from_entry(&row);
        assert!(view.fakten_freigeben.iter().any(|f| f.feld == "stammdaten"));
        assert!(!view.fakten_ablehnen.iter().any(|f| f.feld == "stammdaten"));
        let missing = OperatorAnswer::default();
        assert!(
            matches!(decision_body(&row,CONFIRM,Some(&frozen),&missing), Err(DecisionRefusal::Missing{fields,..}) if fields.contains(&"stammdaten"))
        );
        let master = serde_json::json!({"lokationen":[{"qualifier":"Z17","id":frozen["melo_id"]}]});
        let answer: OperatorAnswer =
            serde_json::from_value(serde_json::json!({"stammdaten":master})).unwrap();
        let body = decision_body(&row, CONFIRM, Some(&frozen), &answer).unwrap();
        assert_eq!(body["stammdaten"], master);
        assert_eq!(body["process_id"], frozen["process_id"]);
        assert!(matches!(
            decision_body(&row, CONFIRM, Some(&body), &answer),
            Err(DecisionRefusal::AnswerFrozen)
        ));
        assert!(matches!(
            decision_body(&row, REJECT, Some(&frozen), &answer),
            Err(DecisionRefusal::FactNotTaken { .. })
        ));
        for pid in [55_039, 55_042, 55_168, 44_039, 44_042, 44_168] {
            row.pid = pid;
            assert!(
                matches!(decision_body(&row, CONFIRM, Some(&frozen), &missing), Err(DecisionRefusal::Missing { fields, .. }) if fields.contains(&"stammdaten")),
                "{pid}"
            );
            assert!(
                decision_body(&row, CONFIRM, Some(&frozen), &answer).is_ok(),
                "{pid}"
            );
        }
        // A Bestätigung Ende MSB states no record of the Messlokation.
        for pid in [55_051, 44_051] {
            row.pid = pid;
            assert!(decision_body(&row, CONFIRM, Some(&frozen), &missing).is_ok());
            assert!(matches!(
                decision_body(&row, CONFIRM, Some(&frozen), &answer),
                Err(DecisionRefusal::FactNotTaken { .. })
            ));
        }
    }

    /// An operator can give every answer the tree publishes: `Z12` with its
    /// date and Frist, `Z14` and `Z01` with their date — and a code that states
    /// neither takes neither.
    #[test]
    fn an_msb_answer_states_the_facts_its_code_asserts() {
        use mako_markt::commands::{
            WIM_GERAETEWECHSEL_ABLEHNEN as REJECT, WIM_GERAETEWECHSEL_BESTAETIGEN as CONFIRM,
        };
        let mut row = entry(CONFIRM, REJECT);
        row.malo_id = None;
        let frozen = serde_json::json!({"melo_id": "DE0001000001234567890000000000001"});
        let answer = |v: serde_json::Value| serde_json::from_value::<OperatorAnswer>(v).unwrap();
        let mut decide = |pid, command, v| {
            row.pid = pid;
            decision_body(&row, command, Some(&frozen), &answer(v))
        };
        let body = decide(
            55_039,
            REJECT,
            serde_json::json!({"antwort_code": "Z12", "abweichender_termin": "2027-04-30",
                "kuendigungsfrist": "03MT+0430"}),
        )
        .unwrap();
        assert_eq!(body["abweichender_termin"], "2027-04-30");
        assert_eq!(body["kuendigungsfrist"], "03MT");
        assert_eq!(body["kuendigungstermin"], "0430");
        let body = decide(
            55_051,
            CONFIRM,
            serde_json::json!({"antwort_code": "Z01", "abweichender_termin": "2027-04-30"}),
        )
        .unwrap();
        assert_eq!(body["abweichender_termin"], "2027-04-30");

        assert!(
            matches!(decide(44_039, REJECT, serde_json::json!({"antwort_code": "Z12"})),
            Err(DecisionRefusal::Missing { fields, .. })
                if fields == ["abweichender_termin", "kuendigungsfrist"])
        );
        for (field, value) in [
            ("kuendigungsfrist", "3 Monate"),
            ("kuendigungsfrist", "03MT"),
            ("kuendigungsfrist", "03MQ+0430"),
            ("abweichender_termin", "30.04.2027"),
        ] {
            let mut v = serde_json::json!({"antwort_code": "Z12",
                "abweichender_termin": "2027-04-30", "kuendigungsfrist": "03MQ"});
            v[field] = value.into();
            assert!(
                matches!(decide(55_039, REJECT, v), Err(DecisionRefusal::InvalidFact { field: f, .. }) if f == field),
                "{value}"
            );
        }
        assert!(matches!(
            decide(
                55_039,
                REJECT,
                serde_json::json!({"antwort_code": "ZC9", "abweichender_termin": "2027-04-30"})
            ),
            Err(DecisionRefusal::FactNotTaken { .. })
        ));
        // An order that named only the Gerät is answered about the Messlokation
        // the operator found.
        row.pid = 44_039;
        let bare = serde_json::json!({});
        let state = |v| decision_body(&row, REJECT, Some(&bare), &answer(v));
        assert!(matches!(state(serde_json::json!({"antwort_code": "ZC9"})),
            Err(DecisionRefusal::Missing { fields, .. }) if fields == ["melo_id"]));
        assert!(matches!(
            state(serde_json::json!({"antwort_code": "ZC9", "melo_id": "12345"})),
            Err(DecisionRefusal::InvalidFact { .. })
        ));
        let melo = frozen["melo_id"].clone();
        let body = state(serde_json::json!({"antwort_code": "ZC9", "melo_id": melo})).unwrap();
        assert_eq!(body["melo_id"], melo);
        assert!(matches!(
            decision_body(
                &row,
                REJECT,
                Some(&frozen),
                &answer(serde_json::json!({"antwort_code": "ZC9", "melo_id": melo}))
            ),
            Err(DecisionRefusal::AnswerFrozen)
        ));
        row.reject_payload = Some(bare.clone());
        assert!(
            crate::freigabe::Freigabe::from_entry(&row)
                .fakten_ablehnen
                .iter()
                .any(|f| f.feld == "melo_id" && f.bezeichnung == "Messlokation")
        );
        row.reject_payload = Some(frozen.clone());
        row.answer_payload = Some(frozen.clone());
        // The view offers what the decision takes, with the codes it goes with.
        row.pid = 55_039;
        row.ablehnung_ebd = Some("E_0200".to_owned());
        let view = crate::freigabe::Freigabe::from_entry(&row);
        let codes = |feld: &str| {
            view.fakten_ablehnen
                .iter()
                .find(|f| f.feld == feld)
                .map(|f| f.nur_codes.clone())
                .unwrap_or_default()
        };
        assert_eq!(codes("kuendigungsfrist"), ["Z12"]);
        assert!(codes("abweichender_termin").contains(&"Z12".to_owned()));
        let freigeben: Vec<_> = view
            .fakten_freigeben
            .iter()
            .map(|f| (f.feld.as_str(), f.nur_codes.len()))
            .collect();
        assert_eq!(freigeben, [("stammdaten", 0), ("abweichender_termin", 1)]);
        // The gMSB commits to the Zuordnungsende the inquiry names.
        row.pid = 55_168;
        row.ablehnung_ebd = Some("E_0240".to_owned());
        let view = crate::freigabe::Freigabe::from_entry(&row);
        assert!(
            view.codes_freigeben
                .unwrap()
                .codes
                .iter()
                .all(|c| c.code != "Z01")
        );
        assert!(view.fakten_freigeben.iter().all(|f| f.feld == "stammdaten"));
    }

    /// An operator refusing a Kündigung states the contract facts of the code,
    /// and is asked for exactly those the module could not freeze.
    #[test]
    fn an_ablehnung_kuendigung_takes_the_contract_facts_of_its_code() {
        use mako_markt::commands::{
            GELI_KUENDIGUNG_ABLEHNEN, GPKE_KUENDIGUNG_ABLEHNEN as REJECT,
            GPKE_KUENDIGUNG_BESTAETIGEN as CONFIRM,
        };
        let mut row = entry(CONFIRM, REJECT);
        row.pid = 55_016;
        row.ablehnung_ebd = Some("E_0614".to_owned());
        let answer = |v: serde_json::Value| serde_json::from_value::<OperatorAnswer>(v).unwrap();
        let decide = |v| decision_body(&row, REJECT, None, &answer(v));
        let voll = serde_json::json!({"antwort_code": "A05", "bestaetigtes_ende": "2027-01-01",
            "bestaetigt_gegenueber": "lieferant", "abweichender_termin": "2027-04-01",
            "kuendigungsfrist": "03MQ"});
        let body = decide(voll.clone()).unwrap();
        for (feld, wert) in voll.as_object().unwrap() {
            assert_eq!(&body[feld], wert);
        }
        let ohne = |v| match decide(v) {
            Err(DecisionRefusal::Missing { fields, .. }) => fields,
            other => panic!("{other:?}"),
        };
        assert_eq!(ohne(serde_json::json!({"antwort_code": "A05"})).len(), 4);
        assert_eq!(
            ohne(serde_json::json!({"antwort_code": "A06"})),
            ["abweichender_termin", "kuendigungsfrist"]
        );
        for (feld, wert) in [
            ("bestaetigt_gegenueber", "nb"),
            ("bestaetigtes_ende", "01.01.2027"),
            ("kuendigungsfrist", "03MT+0401"),
            // A Frist to the end of a quarter ends on a Monatserster.
            ("abweichender_termin", "2027-04-02"),
        ] {
            let mut v = voll.clone();
            v[feld] = wert.into();
            assert!(
                matches!(decide(v), Err(DecisionRefusal::InvalidFact { field, .. }) if field == feld),
                "{wert}"
            );
        }
        assert!(matches!(
            decide(serde_json::json!({"antwort_code": "A08", "kuendigungsfrist": "03MQ"})),
            Err(DecisionRefusal::FactNotTaken { .. })
        ));

        let view = crate::freigabe::Freigabe::from_entry(&row);
        let codes = |feld: &str| {
            let f = view
                .fakten_ablehnen
                .iter()
                .find(|f| f.feld == feld)
                .unwrap();
            (f.nur_codes.clone(), f.werte.len())
        };
        assert_eq!(codes("bestaetigt_gegenueber").1, 2);
        assert!(codes("kuendigungsfrist").0.contains(&"A06".to_owned()));
        assert!(!codes("kuendigungsfrist").0.contains(&"A04".to_owned()));

        // Held with the date `vertragd` gave: the Frist alone is asked for.
        let frozen =
            serde_json::json!({"antwort_code": "Z12", "abweichender_termin": "2027-04-01"});
        let mut held = entry(GELI_KUENDIGUNG_ABLEHNEN, REJECT).with_answer_payload(frozen.clone());
        held.pid = 44_016;
        let view = crate::freigabe::Freigabe::from_entry(&held);
        let gefragt: Vec<_> = view
            .fakten_freigeben
            .iter()
            .map(|f| f.feld.as_str())
            .collect();
        assert_eq!(gefragt, ["kuendigungsfrist"]);
        let release = |v| decision_body(&held, GELI_KUENDIGUNG_ABLEHNEN, Some(&frozen), &answer(v));
        assert!(release(serde_json::json!({"kuendigungsfrist": "01MT"})).is_ok());
        assert!(matches!(
            release(
                serde_json::json!({"kuendigungsfrist": "01MT", "abweichender_termin": "2027-05-01"})
            ),
            Err(DecisionRefusal::AnswerFrozen)
        ));
    }

    /// The entry as `enqueue` stores it.
    fn enqueued(e: ApprovalQueueEntry) -> ApprovalQueueEntry {
        let sha = e.proposal_sha256();
        ApprovalQueueEntry {
            vorschlag_sha256: sha,
            ..e
        }
    }

    fn held_accept() -> ApprovalQueueEntry {
        enqueued(
            entry(
                mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
                mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
            )
            .with_answer_payload(serde_json::json!({
                "antwort_code": "A01", "antwort_tree": "E_0622", "zustimmung": true,
            })),
        )
    }

    #[test]
    fn an_approved_unchanged_answer_is_a_freigabe() {
        use mako_engine::envelope::{Freigabeauftrag, Vorschlag};
        let e = held_accept();
        let command = mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN;
        let body = decision_body(
            &e,
            command,
            e.answer_payload.as_ref(),
            &OperatorAnswer::default(),
        )
        .expect("complete");
        // Key order is not a change: the fingerprint is over the canonical form.
        let reordered: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&body).expect("json")).expect("json");
        assert_eq!(
            e.akteur_der_entscheidung(command, &reordered, "erika"),
            Freigabeauftrag {
                principal: "erika".into(),
                vorschlag: Vorschlag::Regel {
                    name: "test-regel".into()
                },
                unveraendert: true,
            }
        );
    }

    #[test]
    fn an_edited_answer_is_a_freigabe_geaendert() {
        let e = held_accept();
        let command = mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN;
        // The operator's Bemerkung fills a gap the frozen answer left: the
        // dispatched body is no longer the proposal.
        let edited = decision_body(
            &e,
            command,
            e.answer_payload.as_ref(),
            &OperatorAnswer {
                bemerkung: Some("Rückfrage geklärt".into()),
                ..OperatorAnswer::default()
            },
        )
        .expect("complete");
        assert!(
            !e.akteur_der_entscheidung(command, &edited, "erika")
                .unveraendert
        );
        // Rejecting the held Accept dispatches the other command: a change.
        let reject = mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN;
        assert!(
            !e.akteur_der_entscheidung(reject, &edited, "erika")
                .unveraendert
        );
    }

    #[test]
    fn an_escalation_answered_by_the_operator_is_a_freigabe_geaendert() {
        let e = enqueued(entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        ));
        assert_eq!(e.vorschlag_sha256, None, "nothing complete was proposed");
        assert!(
            !e.akteur_der_entscheidung("x", &serde_json::json!({}), "erika")
                .unveraendert,
            "the answer the person stated is no proposal approved unchanged"
        );
    }

    /// A held Accept is approved with what the automatic path would have sent.
    #[test]
    fn a_held_accept_is_dispatched_with_its_frozen_answer() {
        let e = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        )
        .with_answer_payload(serde_json::json!({
            "antwort_code": "A01", "antwort_tree": "E_0622", "zustimmung": true,
        }));
        let body = decision_body(
            &e,
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            e.answer_payload.as_ref(),
            &OperatorAnswer::default(),
        )
        .expect("a frozen answer is complete");
        assert_eq!(body["antwort_code"], "A01");
        assert_eq!(body["malo_id"], "51238696012");
        assert_eq!(body["process_id"], serde_json::json!(Uuid::nil()));
    }

    /// An escalated entry has no answer until the operator states one.
    #[test]
    fn an_escalation_needs_the_operators_antwortcode() {
        let e = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        );
        let refused = decision_body(
            &e,
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            None,
            &OperatorAnswer::default(),
        );
        assert!(
            matches!(&refused, Err(DecisionRefusal::Missing { fields, .. }) if fields == &["antwort_code"]),
            "{refused:?}"
        );
        let answer = OperatorAnswer {
            antwort_code: Some("A01".into()),
            antwort_tree: Some("E_0622".into()),
            ..OperatorAnswer::default()
        };
        let body = decision_body(
            &e,
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            None,
            &answer,
        )
        .expect("complete");
        assert_eq!(body["antwort_code"], "A01");
    }

    #[test]
    fn product_eligibility_cannot_answer_a_control_order() {
        for command in [
            mako_markt::commands::WIM_STEUERUNGSAUFTRAG_BESTAETIGEN,
            mako_markt::commands::WIM_STEUERUNGSAUFTRAG_ABLEHNEN,
        ] {
            assert!(answer_contract(command).is_none());
        }
    }

    /// A refusal's Antwortcode is the operator's; the business key is frozen.
    #[test]
    fn a_reject_carries_every_field_makod_requires() {
        let gpke = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        );
        assert!(matches!(
            decision_body(
                &gpke,
                mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
                None,
                &OperatorAnswer::default()
            ),
            Err(DecisionRefusal::Missing { .. })
        ));
    }

    /// What was shown is what is approved.
    #[test]
    fn a_frozen_answer_cannot_be_edited_on_approval() {
        let e = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        )
        .with_answer_payload(serde_json::json!({ "antwort_code": "A01" }));
        let edited = OperatorAnswer {
            antwort_code: Some("A99".into()),
            ..OperatorAnswer::default()
        };
        assert_eq!(
            decision_body(
                &e,
                mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
                e.answer_payload.as_ref(),
                &edited
            ),
            Err(DecisionRefusal::AnswerFrozen)
        );
    }

    /// A refusal's code must be one of the recorded tree's Ablehnungen.
    #[test]
    fn a_reject_code_outside_the_trees_ablehnungen_is_refused() {
        let e = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        )
        .with_ebd(mako_pruefung::codes::EBD_LIEFERBEGINN);
        let said = |code: &str| OperatorAnswer {
            antwort_code: Some(code.into()),
            ..OperatorAnswer::default()
        };
        // `A51` is the Zustimmung of `E_0623`: no refusal can carry it.
        assert!(matches!(
            check_operator_code(&e, false, &said("A51")),
            Err(DecisionRefusal::CodeOutsideTree { .. })
        ));
        // `A32` is an `E_0622` and an `E_0624` Ablehnung — not an `E_0623` one,
        // so a refusal answering from `E_0623` cannot carry it.
        assert!(matches!(
            check_operator_code(&e, false, &said("A32")),
            Err(DecisionRefusal::CodeOutsideTree { .. })
        ));
        let ablehnung = mako_pruefung::codes::codes_im_cluster(
            mako_pruefung::codes::EBD_LIEFERBEGINN,
            mako_pruefung::codes::Cluster::Ablehnung,
        )
        .next()
        .expect("E_0623 publishes an Ablehnung");
        assert_eq!(
            check_operator_code(&e, false, &said(ablehnung.code)),
            Ok(())
        );
        // …and the same code on an approval is the wrong cluster.
        assert!(check_operator_code(&e, true, &said(ablehnung.code)).is_err());
        assert_eq!(check_operator_code(&e, true, &said("A51")), Ok(()));
        // A tree the decision was not taken in is refused by name.
        let elsewhere = OperatorAnswer {
            antwort_tree: Some("E_0607".into()),
            ..said(ablehnung.code)
        };
        assert!(matches!(
            check_operator_code(&e, false, &elsewhere),
            Err(DecisionRefusal::WrongTree { .. })
        ));
        // No recorded tree: nothing to check against.
        let untyped = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        );
        assert_eq!(check_operator_code(&untyped, false, &said("A32")), Ok(()));
    }

    /// An escalated Vorprüfung is approved out of the tree it hands over to.
    #[test]
    fn a_vorpruefung_escalation_is_approved_from_its_zustimmungs_tree() {
        let e = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        )
        .with_ebd(mako_pruefung::codes::EBD_ANMELDUNG_DIREKT_ABLEHNBAR);
        let answer = OperatorAnswer {
            antwort_code: Some("A51".into()),
            antwort_tree: Some(mako_pruefung::codes::EBD_LIEFERBEGINN.into()),
            ..OperatorAnswer::default()
        };
        assert_eq!(check_operator_code(&e, true, &answer), Ok(()));
    }

    /// Rejecting a held answer overrides it with the other cluster: a held
    /// Ablehnung (the LF queue holds both) is rejected with a Zustimmung.
    #[test]
    fn rejecting_a_held_answer_states_the_other_cluster() {
        let ablehnung = mako_pruefung::codes::codes_im_cluster(
            mako_pruefung::codes::EBD_LIEFERBEGINN,
            mako_pruefung::codes::Cluster::Ablehnung,
        )
        .next()
        .expect("E_0623 publishes an Ablehnung");
        let held_accept = entry(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
        )
        .with_ebd(mako_pruefung::codes::EBD_LIEFERBEGINN)
        .with_answer_payload(serde_json::json!({ "antwort_code": "A51" }));
        let said = |code: &str| OperatorAnswer {
            antwort_code: Some(code.into()),
            ..OperatorAnswer::default()
        };
        assert_eq!(
            check_operator_code(&held_accept, false, &said(ablehnung.code)),
            Ok(())
        );
        assert!(check_operator_code(&held_accept, false, &said("A51")).is_err());

        let held_refusal =
            held_accept.with_answer_payload(serde_json::json!({ "antwort_code": ablehnung.code }));
        assert_eq!(
            check_operator_code(&held_refusal, false, &said("A51")),
            Ok(())
        );
        assert!(check_operator_code(&held_refusal, false, &said(ablehnung.code)).is_err());
    }

    /// A queued 44014 whose Bilanzkreis did not resolve is released with the
    /// operator's: the resolved Abrechnungsintervall stays frozen, the missing
    /// Bilanzkreis is stated, and a value the segment does not admit, a fact
    /// the command does not carry and an overwrite of a frozen one are refused.
    #[test]
    fn a_queued_eog_answer_is_released_with_the_operators_bilanzkreis() {
        use mako_markt::commands::{GELI_EOG_ABLEHNEN, GELI_EOG_BESTAETIGEN};
        let frozen = serde_json::json!({ "abrechnungsintervall_monate": 12 });
        let e = entry(GELI_EOG_BESTAETIGEN, GELI_EOG_ABLEHNEN).with_answer_payload(frozen.clone());
        let code = || OperatorAnswer {
            antwort_code: Some("E15".into()),
            ..OperatorAnswer::default()
        };

        let refused = decision_body(&e, GELI_EOG_BESTAETIGEN, Some(&frozen), &code());
        assert!(
            matches!(&refused, Err(DecisionRefusal::Missing { fields, .. }) if fields == &["bilanzkreis"]),
            "{refused:?}"
        );

        let body = decision_body(
            &e,
            GELI_EOG_BESTAETIGEN,
            Some(&frozen),
            &OperatorAnswer {
                bilanzkreis: Some("BKGAS0001".into()),
                ..code()
            },
        )
        .expect("the stated Bilanzkreis fills the gap");
        assert_eq!(body["bilanzkreis"], "BKGAS0001");
        assert_eq!(body["abrechnungsintervall_monate"], 12);

        let overwrite = decision_body(
            &e,
            GELI_EOG_BESTAETIGEN,
            Some(&frozen),
            &OperatorAnswer {
                bilanzkreis: Some("BKGAS0001".into()),
                abrechnungsintervall_monate: Some(3),
                ..code()
            },
        );
        assert_eq!(overwrite, Err(DecisionRefusal::AnswerFrozen));

        let invalid = decision_body(
            &e,
            GELI_EOG_BESTAETIGEN,
            None,
            &OperatorAnswer {
                abrechnungsintervall_monate: Some(2),
                ..code()
            },
        );
        assert!(
            matches!(
                invalid,
                Err(DecisionRefusal::InvalidFact {
                    field: "abrechnungsintervall_monate",
                    ..
                })
            ),
            "{invalid:?}"
        );

        let not_taken = decision_body(
            &e,
            GELI_EOG_ABLEHNEN,
            None,
            &OperatorAnswer {
                antwort_code: Some("A02".into()),
                bilanzkreis: Some("BKGAS0001".into()),
                ..OperatorAnswer::default()
            },
        );
        assert!(
            matches!(
                not_taken,
                Err(DecisionRefusal::FactNotTaken {
                    field: "bilanzkreis",
                    ..
                })
            ),
            "{not_taken:?}"
        );
    }

    /// A held 55017 that owes its Vorjahresverbrauch asks for it, takes it as
    /// the number it is, and refuses the release without it; a body that owes
    /// none does not take one (UTILMD AHB Strom 2.2 Kap. 8.1, Bedingung `[480]`).
    #[test]
    fn a_held_55017_owes_its_vorjahresverbrauch_to_the_operator() {
        use mako_markt::commands::{GPKE_KUENDIGUNG_ABLEHNEN, GPKE_KUENDIGUNG_BESTAETIGEN};
        let e = entry(GPKE_KUENDIGUNG_BESTAETIGEN, GPKE_KUENDIGUNG_ABLEHNEN);
        let held = serde_json::json!({
            "antwort_code": "A09",
            "antwort_codeliste": "E_0614",
            "malo_id": "51238696012",
            VORJAHRESVERBRAUCH: null,
        });
        assert_eq!(
            fehlende_fakten(GPKE_KUENDIGUNG_BESTAETIGEN, Some(&held)),
            [VORJAHRESVERBRAUCH]
        );
        let release = |kwh: Option<u64>, frozen: &serde_json::Value| {
            decision_body(
                &e,
                GPKE_KUENDIGUNG_BESTAETIGEN,
                Some(frozen),
                &OperatorAnswer {
                    vorjahresverbrauch_kwh: kwh,
                    ..OperatorAnswer::default()
                },
            )
        };
        let body = release(Some(3_250), &held).expect("the figure fills the owed slot");
        assert_eq!(body[VORJAHRESVERBRAUCH], 3_250);
        assert!(
            matches!(release(None, &held), Err(DecisionRefusal::Missing { fields, .. })
                if fields == [VORJAHRESVERBRAUCH])
        );
        let mut complete = held.clone();
        complete[VORJAHRESVERBRAUCH] = serde_json::json!(1_000);
        assert!(fehlende_fakten(GPKE_KUENDIGUNG_BESTAETIGEN, Some(&complete)).is_empty());
        assert!(matches!(
            release(Some(3_250), &complete),
            Err(DecisionRefusal::AnswerFrozen)
        ));
        complete.as_object_mut().unwrap().remove(VORJAHRESVERBRAUCH);
        assert!(matches!(
            release(Some(3_250), &complete),
            Err(DecisionRefusal::FactNotTaken {
                field: VORJAHRESVERBRAUCH,
                ..
            })
        ));
    }

    /// A 55015 from the queue carries the operator's note beside `A99` — and
    /// asks for it there — and refuses it beside any other code (UTILMD AHB
    /// Strom 2.2 Kap. 8.6, Bedingung `[48]`).
    #[test]
    fn a_queued_55015_carries_a_note_beside_a99_alone() {
        use mako_markt::commands::{GPKE_EOG_ABLEHNEN, GPKE_EOG_BESTAETIGEN};
        let e = entry(GPKE_EOG_BESTAETIGEN, GPKE_EOG_ABLEHNEN);
        let decide = |code: &str, note: Option<&str>| {
            decision_body(
                &e,
                GPKE_EOG_ABLEHNEN,
                None,
                &OperatorAnswer {
                    antwort_code: Some(code.into()),
                    bemerkung: note.map(Into::into),
                    ..OperatorAnswer::default()
                },
            )
        };
        let body = decide("A99", Some("Kunde zieht nicht ein")).expect("A99 with its note");
        assert_eq!(body["bemerkung"], "Kunde zieht nicht ein");
        assert!(
            matches!(decide("A99", None), Err(DecisionRefusal::Missing { fields, .. })
                if fields == ["bemerkung"])
        );
        assert!(matches!(
            decide("A05", Some("Hinweis")),
            Err(DecisionRefusal::FactNotTaken {
                field: "bemerkung",
                ..
            })
        ));
        assert!(decide("A05", None).is_ok());
        assert!(!accepts_note(GPKE_EOG_BESTAETIGEN));
        assert!(accepts_note(GPKE_EOG_ABLEHNEN));
    }

    /// A Strom 55014 from the queue states its Versorgungsart, Bilanzkreis and
    /// Grundlage nach EnFG; a code `CCI+Z36` does not publish is refused.
    #[test]
    fn a_queued_55014_needs_versorgungsart_bilanzkreis_and_enfg() {
        use mako_markt::commands::{GPKE_EOG_ABLEHNEN, GPKE_EOG_BESTAETIGEN};
        let e = entry(GPKE_EOG_BESTAETIGEN, GPKE_EOG_ABLEHNEN);
        let refused = decision_body(&e, GPKE_EOG_BESTAETIGEN, None, &OperatorAnswer::default());
        assert!(
            matches!(&refused, Err(DecisionRefusal::Missing { fields, .. })
                if fields == &["versorgungsart", "bilanzkreis", "enfg"]),
            "{refused:?}"
        );
        // `ZF9+<Grund>` goes out as both keys; `ZG0` as the Grundlage alone.
        for (wert, grundlage, grund) in [("ZF9+ZU6", "ZF9", Some("ZU6")), ("ZG0", "ZG0", None)] {
            let body = decision_body(
                &e,
                GPKE_EOG_BESTAETIGEN,
                None,
                &OperatorAnswer {
                    versorgungsart: Some("ZC9".into()),
                    bilanzkreis: Some("11XBK-STD------Y".into()),
                    enfg: Some(wert.into()),
                    ..OperatorAnswer::default()
                },
            )
            .expect("a complete 55014 body");
            assert_eq!(body["enfg_grundlage"], grundlage);
            assert_eq!(body.get("enfg_grund").and_then(|v| v.as_str()), grund);
        }
        for falsch in ["ZF9", "ZG0+ZU6", "ZU6"] {
            let refused = decision_body(
                &e,
                GPKE_EOG_BESTAETIGEN,
                None,
                &OperatorAnswer {
                    enfg: Some(falsch.into()),
                    ..OperatorAnswer::default()
                },
            );
            assert!(
                matches!(
                    refused,
                    Err(DecisionRefusal::InvalidFact { field: "enfg", .. })
                ),
                "{falsch}: {refused:?}"
            );
        }
        let wrong = decision_body(
            &e,
            GPKE_EOG_BESTAETIGEN,
            None,
            &OperatorAnswer {
                versorgungsart: Some("ZZD".into()),
                ..OperatorAnswer::default()
            },
        );
        assert!(
            matches!(
                wrong,
                Err(DecisionRefusal::InvalidFact {
                    field: "versorgungsart",
                    ..
                })
            ),
            "{wrong:?}"
        );
    }
}
