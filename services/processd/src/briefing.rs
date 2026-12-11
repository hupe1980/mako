//! Role-visible evidence for the grid operator's GPKE Lieferbeginn step 4, as known at an instant.

use mako_service::{ApiError, ApiResult};
use serde::Serialize;
use sqlx::{PgPool, Row as _};
use time::OffsetDateTime;
use uuid::Uuid;

const RULE: &str = "BK6-24-174 Anlage 1b, GPKE Teil 2, Kap. 2.1.2 Nr. 4, S. 20–22";

#[derive(Debug, Clone, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
pub struct Evidence {
    pub event_id: String,
    pub reference: String,
    pub kind: EvidenceKind,
    pub archive_id: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub occurred_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub observed_at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Request,
    Receipt,
    Expiry,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    Unknown,
    ReceivedInTime,
    ConfirmedBySilence,
    ConflictingEvidence,
}

#[derive(Debug, Clone, Copy, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextAction {
    ObtainGridReceiptOrExpiry,
    InspectSupplierReply,
    ContinueWithConfirmation,
    ReviewReceiptAndExpiry,
}

#[derive(Debug, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
pub struct InquiryBriefing {
    #[schemars(with = "String")]
    pub process_id: Uuid,
    pub supplier: String,
    pub grid_operator: String,
    pub request_pid: u32,
    pub expected_reply_pids: Vec<u32>,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub due_at: OffsetDateTime,
    pub finding: Finding,
    pub next_action: NextAction,
    pub source: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
pub struct CaseBriefing {
    #[schemars(with = "String")]
    pub application_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub as_of: OffsetDateTime,
    pub inquiries: Vec<InquiryBriefing>,
    pub cases: CaseCounts,
}

/// Operator cases on this application and its visible inquiries.
#[derive(Debug, Default, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
pub struct CaseCounts {
    pub opened: i64,
    pub explained: i64,
    pub unknown: i64,
    pub closed: i64,
    pub reopened: i64,
}

fn evaluate(due: OffsetDateTime, as_of: OffsetDateTime, evidence: &[Evidence]) -> Finding {
    let visible = evidence
        .iter()
        .filter(|e| e.observed_at <= as_of && e.occurred_at <= as_of);
    let received = visible
        .clone()
        .any(|e| e.kind == EvidenceKind::Receipt && e.occurred_at <= due);
    let expired = visible
        .clone()
        .any(|e| e.kind == EvidenceKind::Expiry && e.occurred_at >= due);
    match (received, expired) {
        (true, true) => Finding::ConflictingEvidence,
        (true, false) => Finding::ReceivedInTime,
        (false, true) => Finding::ConfirmedBySilence,
        (false, false) => Finding::Unknown,
    }
}

/// Read the authenticated NB's individual 55010 inquiries, including all visible receipts and expiries.
#[must_use = "The query can fail"]
pub async fn read(
    pool: &PgPool,
    tenant: &str,
    roles: &[String],
    application_id: Uuid,
    as_of: OffsetDateTime,
) -> ApiResult<CaseBriefing> {
    if !roles.iter().any(|r| r.eq_ignore_ascii_case("NB")) {
        return Err(ApiError::NotFound);
    }
    let mut snapshot = pool.begin().await.map_err(ApiError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *snapshot)
        .await
        .map_err(ApiError::internal)?;
    let rows = sqlx::query("SELECT i.process_id, i.supplier, i.grid_operator, a.received_at, e.event_id, e.reference, e.archive_id, e.kind, e.occurred_at, e.observed_at
        FROM switch_inquiries i JOIN abmeldeanfragen a ON (a.tenant,a.anmeldung_process_id)=(i.tenant,i.application_id)
        LEFT JOIN switch_evidence e ON (e.tenant,e.process_id,e.supplier,e.grid_operator)=(i.tenant,i.process_id,i.supplier,i.grid_operator)
        AND e.observed_at <= $3 AND e.occurred_at <= $3
        WHERE i.tenant=$1 AND i.application_id=$2 AND i.observed_at <= $3
        ORDER BY i.process_id, e.observed_at, e.event_id")
        .bind(tenant)
        .bind(application_id)
        .bind(as_of)
        .fetch_all(&mut *snapshot)
        .await.map_err(ApiError::internal)?;
    let mut inquiries: Vec<InquiryBriefing> = Vec::new();
    for row in rows {
        let id: Uuid = row.get("process_id");
        if inquiries.last().is_none_or(|i| i.process_id != id) {
            let due_at = mako_fristen::antwort::antwort_deadline(55_010, row.get("received_at"))
                .ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!("no published deadline for 55010"))
                })?;
            inquiries.push(InquiryBriefing {
                process_id: id,
                supplier: row.get("supplier"),
                grid_operator: row.get("grid_operator"),
                request_pid: 55_010,
                expected_reply_pids: mako_gpke::beendigung_zuordnung::ANTWORT_PIDS.to_vec(),
                due_at,
                finding: Finding::Unknown,
                next_action: NextAction::ObtainGridReceiptOrExpiry,
                source: RULE.into(),
                evidence: Vec::new(),
            });
        }
        if let Some(event_id) = row.get::<Option<String>, _>("event_id")
            && let Some(inquiry) = inquiries.last_mut()
        {
            inquiry.evidence.push(Evidence {
                event_id,
                reference: row.get("reference"),
                archive_id: row.get("archive_id"),
                kind: match row.get::<&str, _>("kind") {
                    "receipt" => EvidenceKind::Receipt,
                    "request" => EvidenceKind::Request,
                    _ => EvidenceKind::Expiry,
                },
                occurred_at: row.get("occurred_at"),
                observed_at: row.get("observed_at"),
            });
        }
    }
    if inquiries.is_empty() {
        return Err(ApiError::NotFound);
    }
    for i in &mut inquiries {
        i.finding = evaluate(i.due_at, as_of, &i.evidence);
        i.next_action = match i.finding {
            Finding::Unknown => NextAction::ObtainGridReceiptOrExpiry,
            Finding::ReceivedInTime => NextAction::InspectSupplierReply,
            Finding::ConfirmedBySilence => NextAction::ContinueWithConfirmation,
            Finding::ConflictingEvidence => NextAction::ReviewReceiptAndExpiry,
        };
    }
    let mut processes = vec![application_id];
    let mut explained: Vec<_> = inquiries
        .iter()
        .filter(|i| {
            matches!(
                i.finding,
                Finding::ReceivedInTime | Finding::ConfirmedBySilence
            )
        })
        .map(|i| i.process_id)
        .collect();
    if explained.len() == inquiries.len() {
        explained.push(application_id);
    }
    processes.extend(inquiries.iter().map(|i| i.process_id));
    let counts = sqlx::query("WITH visible AS (
            SELECT k.*, lag(k.closed_at) OVER (PARTITION BY k.partner_mp_id,k.message_ref ORDER BY k.observed_at,k.id) AS previous_close
            FROM klaerfaelle k WHERE k.tenant=$1 AND k.process_id = ANY($2) AND k.observed_at <= $3 AND k.opened_at <= $3)
        SELECT count(*) AS opened, count(*) FILTER (WHERE process_id=ANY($4)) AS explained,
            count(*) FILTER (WHERE closed_at <= $3) AS closed,
            count(*) FILTER (WHERE previous_close <= observed_at) AS reopened FROM visible")
        .bind(tenant)
        .bind(&processes)
        .bind(as_of)
        .bind(&explained)
        .fetch_one(&mut *snapshot)
        .await.map_err(ApiError::internal)?;
    snapshot.commit().await.map_err(ApiError::internal)?;
    let opened = counts.get("opened");
    let explained = counts.get("explained");
    let cases = CaseCounts {
        opened,
        explained,
        unknown: opened - explained,
        closed: counts.get("closed"),
        reopened: counts.get("reopened"),
    };
    Ok(CaseBriefing {
        application_id,
        as_of,
        cases,
        inquiries,
    })
}

/// Store only the signed recipient's transport fact or the NB workflow's explicit expiry.
pub(crate) async fn observe(
    pool: &PgPool,
    tenant: &str,
    identity: &crate::config::Identitaet,
    signed: bool,
    event: &serde_json::Value,
    at: OffsetDateTime,
) -> ApiResult<()> {
    let data = &event["data"];
    let request = event["type"] == mako_events::mako::MESSAGE_SENT && data["check_id"] == 55_010;
    let receipt = event["type"] == mako_events::mako::MESSAGE_RECEIVED
        && matches!(data["check_id"].as_u64(), Some(55_011 | 55_012));
    let expiry = event["type"] == mako_events::mako::ABMELDEANFRAGE_BEANTWORTET
        && data["pid"] == 55_010
        && data["fristablauf"] == true;
    if !(receipt || request || expiry) {
        return Ok(());
    }
    let (grid, supplier, process, reference, kind) = if expiry {
        (
            &data["grid_operator"],
            &data["lfa_mp_id"],
            &event["subject"],
            &event["causationid"],
            "expiry",
        )
    } else {
        if data["process"].is_null() {
            return Ok(());
        }
        let (grid, supplier, direction, kind) = if receipt {
            (&data["to"], &data["from"], "received", "receipt")
        } else {
            (&data["from"], &data["to"], "sent", "request")
        };
        if data["message"] != "UTILMD"
            || data["direction"] != direction
            || data["process"] != event["correlationid"]
        {
            return Err(ApiError::unprocessable("invalid NB transport evidence"));
        }
        (
            grid,
            supplier,
            &event["correlationid"],
            &data["reference"],
            kind,
        )
    };
    let Some(grid) = grid.as_str().filter(|g| identity.is_nb(g)) else {
        return Ok(());
    };
    if !signed || event["source"] != mako_service::source("marktd", tenant) {
        return Ok(());
    }
    let invalid = || {
        ApiError::unprocessable("missing NB evidence identity").with_code("invalid_switch_evidence")
    };
    let id = event["causationid"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let supplier = supplier
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let reference = reference
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let archive_id = if request || receipt {
        Some(
            data["archive_id"]
                .as_str()
                .filter(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                })
                .ok_or_else(invalid)?,
        )
    } else {
        None
    };
    let process = process
        .as_str()
        .and_then(|v| v.parse::<Uuid>().ok())
        .ok_or_else(invalid)?;
    let written = sqlx::query("INSERT INTO switch_evidence (tenant,process_id,event_id,kind,grid_operator,supplier,reference,occurred_at,archive_id)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (tenant,event_id) DO UPDATE SET event_id=excluded.event_id
        WHERE (switch_evidence.process_id,switch_evidence.kind,switch_evidence.grid_operator,switch_evidence.supplier,switch_evidence.reference,switch_evidence.occurred_at)
            =(excluded.process_id,excluded.kind,excluded.grid_operator,excluded.supplier,excluded.reference,excluded.occurred_at) AND switch_evidence.archive_id IS NOT DISTINCT FROM excluded.archive_id")
                .bind(tenant)
        .bind(process)
        .bind(id)
        .bind(kind)
        .bind(grid)
        .bind(supplier)
        .bind(reference)
        .bind(at)
        .bind(archive_id)
        .execute(pool)
        .await.map_err(ApiError::internal)?;
    if written.rows_affected() != 1 {
        return Err(ApiError::conflict("NB evidence identity changed")
            .with_code("switch_evidence_conflict"));
    }
    Ok(())
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AsOf {
    #[serde(with = "time::serde::rfc3339")]
    pub as_of: OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const DUE: OffsetDateTime = datetime!(2026-12-11 09:00 +01:00);

    fn fact(kind: EvidenceKind, occurred_minutes: i64, observed_minutes: i64) -> Evidence {
        Evidence {
            kind,
            event_id: "event".into(),
            reference: "reply".into(),
            archive_id: None,
            occurred_at: DUE + time::Duration::minutes(occurred_minutes),
            observed_at: DUE + time::Duration::minutes(observed_minutes),
        }
    }

    #[test]
    fn stale_evidence_never_establishes_silence() {
        let late = fact(EvidenceKind::Receipt, 12, 12);
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(5), &[]),
            Finding::Unknown
        );
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(15), &[late]),
            Finding::Unknown
        );
    }

    #[test]
    fn timely_receipt_first_seen_at_0912_stays_hidden_as_of_0905() {
        let facts = [fact(EvidenceKind::Receipt, -1, 12)];
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(5), &facts),
            Finding::Unknown
        );
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(15), &facts),
            Finding::ReceivedInTime
        );
    }

    #[test]
    fn recorded_expiry_stands_after_a_late_answer() {
        let facts = [
            fact(EvidenceKind::Expiry, 0, 0),
            fact(EvidenceKind::Receipt, 12, 12),
        ];
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(15), &facts),
            Finding::ConfirmedBySilence
        );
    }

    #[test]
    fn timely_receipt_and_recorded_expiry_need_review() {
        let facts = [
            fact(EvidenceKind::Expiry, 0, 0),
            fact(EvidenceKind::Receipt, 0, 12),
        ];
        assert_eq!(
            evaluate(DUE, DUE + time::Duration::minutes(15), &facts),
            Finding::ConflictingEvidence
        );
    }
    #[tokio::test]
    #[ignore = "requires Docker (testcontainers PostgreSQL)"]
    async fn db_scenarios_signed_evidence_is_visible_only_to_its_grid_role_as_of_the_cutoff() {
        let (pool, _container) = mako_test_support::postgres::postgres(3).await;
        crate::pg::MIGRATOR.run(&pool).await.unwrap();
        let tenant = "stadtwerke-musterstadt";
        let parent = Uuid::new_v4();
        let child = Uuid::new_v4();
        let grid = "9900357000004";
        let supplier = "9900357000028";
        sqlx::query("INSERT INTO abmeldeanfragen (anmeldung_process_id,tenant,malo_id,lfn_mp_id,lfa_mp_ids,pid,anfrage,meldung,received_at) VALUES ($1,$2,'51238696012','lfn',ARRAY[$3::text],55001,'{}','{}',$4)")
            .bind(parent).bind(tenant).bind(supplier).bind(datetime!(2026-12-10 10:00 +01:00)).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO switch_inquiries (tenant,process_id,application_id,supplier,grid_operator,observed_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(tenant).bind(child).bind(parent).bind(supplier).bind(grid).bind(DUE-time::Duration::minutes(20)).execute(&pool).await.unwrap();
        let identity = crate::config::Identitaet {
            nb: vec![grid.into()],
            lf: vec![],
            msb: vec![],
        };
        let stale = DUE + time::Duration::minutes(5);
        let later = DUE + time::Duration::minutes(15);
        let roles = vec!["NB".into()];
        let query = |instant| read(&pool, tenant, &roles, parent, instant);
        let receipt = serde_json::json!({"type":mako_events::mako::MESSAGE_RECEIVED,"source":mako_service::source("marktd",tenant),"causationid":"receipt-1","correlationid":child,"data":{"process":child,"direction":"received","message":"UTILMD","check_id":55011,"from":supplier,"to":grid,"reference":"UNH-1","archive_id":"a".repeat(64)}});
        let request = serde_json::json!({"type":mako_events::mako::MESSAGE_SENT,"source":mako_service::source("marktd",tenant),"causationid":"request-1","correlationid":child,"data":{"process":child,"direction":"sent","message":"UTILMD","check_id":55010,"from":grid,"to":supplier,"reference":"UNH-0","archive_id":"b".repeat(64)}});
        let sent = DUE - time::Duration::minutes(5);
        observe(&pool, tenant, &identity, true, &request, sent)
            .await
            .unwrap();
        sqlx::query("UPDATE switch_evidence SET observed_at=$2 WHERE tenant=$1 AND kind='request'")
            .bind(tenant)
            .bind(sent)
            .execute(&pool)
            .await
            .unwrap();
        let arrived = DUE - time::Duration::minutes(1);
        observe(&pool, tenant, &identity, false, &receipt, arrived)
            .await
            .unwrap();
        assert_eq!(
            query(stale).await.unwrap().inquiries[0].finding,
            Finding::Unknown
        );
        observe(&pool, tenant, &identity, true, &receipt, arrived)
            .await
            .unwrap();
        sqlx::query("UPDATE switch_evidence SET observed_at=$2 WHERE tenant=$1 AND kind='receipt'")
            .bind(tenant)
            .bind(DUE + time::Duration::minutes(12))
            .execute(&pool)
            .await
            .unwrap();
        observe(&pool, tenant, &identity, true, &receipt, arrived)
            .await
            .unwrap();
        let unknown = query(stale).await.unwrap();
        assert_eq!(unknown.inquiries.len(), 1);
        assert_eq!(unknown.inquiries[0].evidence[0].kind, EvidenceKind::Request);
        assert_eq!(unknown.inquiries[0].evidence[0].observed_at, sent);
        assert_eq!(unknown.inquiries[0].due_at, DUE);
        assert_eq!(unknown.inquiries[0].finding, Finding::Unknown);
        let explained = query(later).await.unwrap();
        assert_eq!(explained.inquiries[0].finding, Finding::ReceivedInTime);
        assert_eq!(explained.inquiries[0].evidence.len(), 2);
        assert_eq!(explained.inquiries[0].evidence[1].reference, "UNH-1");
        assert!(matches!(
            read(&pool, tenant, &["LF".into()], parent, later).await,
            Err(ApiError::NotFound)
        ));
        assert!(matches!(
            read(&pool, "another-city", &roles, parent, later).await,
            Err(ApiError::NotFound)
        ));
        assert!(
            observe(&pool, tenant, &identity, true, &receipt, DUE)
                .await
                .is_err()
        );
        let expiry = serde_json::json!({"type":mako_events::mako::ABMELDEANFRAGE_BEANTWORTET,"source":mako_service::source("marktd",tenant),"causationid":"expiry-1","subject":child,"data":{"pid":55010,"fristablauf":true,"grid_operator":grid,"lfa_mp_id":supplier}});
        observe(&pool, tenant, &identity, true, &expiry, DUE)
            .await
            .unwrap();
        sqlx::query("UPDATE switch_evidence SET observed_at=$2 WHERE tenant=$1 AND kind='expiry'")
            .bind(tenant)
            .bind(DUE)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            query(stale).await.unwrap().inquiries[0].finding,
            Finding::ConfirmedBySilence
        );
        assert_eq!(
            query(later).await.unwrap().inquiries[0].finding,
            Finding::ConflictingEvidence
        );
        sqlx::query(
            "UPDATE switch_evidence SET occurred_at=observed_at WHERE tenant=$1 AND kind='receipt'",
        )
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        let evidence = query(later).await.unwrap();
        assert_eq!(evidence.inquiries[0].finding, Finding::ConfirmedBySilence);
        assert_eq!(evidence.inquiries[0].evidence.len(), 3);
        // A second signal after closure opens a distinct operator case on the same message.
        for (opened, closed) in [(-10, Some(-5)), (2, None)] {
            sqlx::query("INSERT INTO klaerfaelle (id,tenant,message_ref,process_id,origins,ursache_code,ursache_liste,aktion,hinweis,state,closed_at,opened_at,observed_at,last_signal_at)
                VALUES ($1,$2,'reply-1',$3,ARRAY['frist_missed'],'frist','frist','escalate_to_operator','review',$4,$5,$6,$6,$6)")
                .bind(Uuid::new_v4()).bind(tenant).bind(child).bind(if closed.is_some() {"resolved"}else{"open"}).bind(closed.map(|v|DUE+time::Duration::minutes(v))).bind(DUE+time::Duration::minutes(opened)).execute(&pool).await.unwrap();
        }
        let counts = query(later).await.unwrap().cases;
        assert_eq!(
            (
                counts.opened,
                counts.explained,
                counts.unknown,
                counts.closed,
                counts.reopened
            ),
            (2, 2, 0, 1, 1)
        );
    }
}
