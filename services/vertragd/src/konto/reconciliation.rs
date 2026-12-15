//! Bind a reviewed item to a commissioned case. Physical times come only from the sector.

use mako_service::{ApiError, ApiResult, http::Upstream};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Link {
    client_reference: String,
    item: String,
    account: String,
    binding_id: String,
    evidence_digest: String,
    case_id: Uuid,
}

#[derive(Deserialize)]
struct Execution {
    tenant: String,
    order_id: Uuid,
    process_id: Uuid,
    pid: u32,
    malo_id: String,
    lf_mp_id: String,
    issued_at: i64,
    earliest_start: Option<i64>,
    executed_at: Option<i64>,
    unfulfilled: Option<String>,
}

#[derive(Deserialize)]
struct Evidence {
    suspension: Execution,
    restoration: Option<Execution>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Reconciliation {
    case_id: Uuid,
    unfulfilled: Option<String>,
    suspended_at: Option<i64>,
    restored_at: Option<i64>,
}

fn mismatch() -> ApiError {
    ApiError::conflict("The supplier order does not match this reviewed suspension")
        .with_code("suspension_evidence_mismatch")
}

#[derive(sqlx::FromRow)]
struct Item {
    state: String,
    malo_id: String,
    legal_evidence: sqlx::types::Json<super::Suspension>,
    sector_case: Option<Uuid>,
    sector_process: Option<Uuid>,
    executed_at: Option<OffsetDateTime>,
    restored_at: Option<OffsetDateTime>,
    restoration_process: Option<Uuid>,
}

#[must_use = "check the linked sector case"]
pub async fn link_case(
    pool: &PgPool,
    tenant: &str,
    lf: &str,
    actor: &str,
    link: &Link,
    api: &Upstream,
) -> ApiResult<Reconciliation> {
    let evidence: Evidence = api
        .json(api.get(&format!(
            "/api/v1/dunning/{}/supplier-execution",
            link.case_id
        )))
        .await
        .map_err(|e| ApiError::upstream("accountingd", e))?
        .ok_or_else(mismatch)?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("konto-order/{tenant}/{}", link.account))
        .execute(&mut *tx)
        .await?;
    let item: Item = sqlx::query_as(
        "SELECT i.state, i.malo_id, i.legal_evidence, i.sector_case, i.sector_process,
               i.executed_at, i.restored_at, i.restoration_process
        FROM konto_order_items i JOIN konto_orders o USING(tenant,reference)
        WHERE i.tenant=$1 AND i.reference=$2 AND i.item_id=$3 AND o.account=$4 AND i.binding_id=$5 AND i.action='suspend'
        AND i.legal_evidence->>'evidence_digest'=$6 AND ((i.state='held' AND i.reason='commissioning_required') OR i.sector_case=$7)
        FOR UPDATE OF i",
    )
    .bind(tenant).bind(&link.client_reference).bind(&link.item).bind(&link.account)
        .bind(&link.binding_id).bind(&link.evidence_digest).bind(link.case_id).fetch_optional(&mut *tx).await?.ok_or_else(mismatch)?;
    let s = &evidence.suspension;
    let instant = |value| OffsetDateTime::from_unix_timestamp(value).map_err(|_| mismatch());
    let midnight = |date: &str| {
        time::Date::parse(
            date,
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .map(|day| mako_fristen::berlin_midnight(day).unix_timestamp())
        .map_err(|_| mismatch())
    };
    let earliest = s.earliest_start.ok_or_else(mismatch)?;
    let local = |order: &Execution| {
        order.tenant == tenant && order.lf_mp_id == lf && order.malo_id == item.malo_id
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if !local(s)
        || s.pid != 17115
        || s.order_id != link.case_id
        || s.issued_at > now
        || s.issued_at < midnight(&item.legal_evidence.decided_on)?
        || earliest < midnight(&item.legal_evidence.earliest.date)?
        || s.executed_at
            .is_some_and(|t| t < earliest || t < s.issued_at || t > now)
        || item.sector_process.is_some_and(|id| id != s.process_id)
    {
        return Err(mismatch());
    }
    let state = match (s.unfulfilled.as_deref(), s.executed_at) {
        (None, None) => "held",
        (None, Some(_)) => "completed",
        (Some(state @ ("rejected" | "cancelled" | "failed")), None) => state,
        _ => return Err(mismatch()),
    };
    if item.state != "held" && item.state != state {
        return Err(mismatch());
    }
    let executed = s.executed_at.map(instant).transpose()?;
    let restoration = evidence.restoration.as_ref();
    if let Some(r) = restoration
        && (!local(r)
            || (r.unfulfilled.is_some() && r.executed_at.is_some())
            || r.pid != 17117
            || r.issued_at > now
            || r.earliest_start.is_some()
            || r.order_id == s.order_id
            || r.process_id == s.process_id
            // ORDERS records the commissioning minute.
            || s.executed_at.is_none_or(|t| t.div_euclid(60) > r.issued_at.div_euclid(60))
            || r.executed_at
                .is_some_and(|t| t < r.issued_at || t > now || Some(t) < s.executed_at))
    {
        return Err(mismatch());
    }
    let restored_at = restoration.and_then(|r| r.executed_at);
    let restored = restored_at.map(instant).transpose()?;
    let restoration_process = restoration
        .filter(|_| restored.is_some())
        .map(|r| r.process_id);
    if item.executed_at.is_some() && item.executed_at != executed
        || item.restored_at.is_some()
            && (item.restored_at != restored || item.restoration_process != restoration_process)
    {
        return Err(mismatch());
    }
    let changed = item.sector_case.is_none() || item.state != state;
    if changed || item.restored_at != restored {
        sqlx::query(
            "UPDATE konto_order_items SET sector_case=$4, sector_process=$5,
            linked_by=COALESCE(linked_by,$6), linked_at=COALESCE(linked_at,now()),
            executed_at=$7,restored_at=$8,restoration_process=$9,state=$10,
            reason=CASE WHEN $10='held' THEN 'physical_outcome_required' WHEN $10<>'completed'
                        THEN 'supplier_not_executed' END
            WHERE tenant=$1 AND reference=$2 AND item_id=$3",
        )
        .bind(tenant)
        .bind(&link.client_reference)
        .bind(&link.item)
        .bind(link.case_id)
        .bind(s.process_id)
        .bind(actor)
        .bind(executed)
        .bind(restored)
        .bind(restoration_process)
        .bind(state)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            if e.as_database_error()
                .is_some_and(|e| e.is_unique_violation())
            {
                mismatch()
            } else {
                e.into()
            }
        })?;
        if changed {
            super::publish(&mut tx, tenant, &link.client_reference)
                .await
                .map_err(ApiError::internal)?;
        }
        if restored.is_some() || s.unfulfilled.is_some() {
            let lifts: Vec<String> = sqlx::query_scalar(
                "UPDATE konto_order_items SET state='completed', reason=NULL
                WHERE tenant=$1 AND original_reference=$2
                AND original_item_id=$3 AND action='resume' AND state='held' AND reason='physical_outcome_required'
                RETURNING reference",
            )
                .bind(tenant).bind(&link.client_reference).bind(&link.item).fetch_all(&mut *tx).await?;
            for reference in lifts.into_iter().collect::<std::collections::BTreeSet<_>>() {
                super::publish(&mut tx, tenant, &reference)
                    .await
                    .map_err(ApiError::internal)?;
            }
        }
    }
    tx.commit().await?;
    Ok(Reconciliation {
        case_id: link.case_id,
        unfulfilled: s.unfulfilled.clone(),
        suspended_at: s.executed_at,
        restored_at,
    })
}

#[cfg(test)]
mod tests {
    use mako_service::cedar::{CedarEnforcer, CedarPrincipal};

    #[test]
    fn only_a_local_operator_can_link_a_sector_case() {
        let cedar =
            CedarEnforcer::from_policy_str(include_str!("../../policies/vertragd.cedar")).unwrap();
        for (tenant, role, allowed) in [
            ("local", "LF", false),
            ("local", "ADMIN", true),
            ("other", "ADMIN", false),
        ] {
            let principal = CedarPrincipal {
                sub: "person".into(),
                tenant: tenant.into(),
                roles: vec![role.to_owned()],
            };
            assert_eq!(
                cedar
                    .check(&principal, "reconcile-suspension", "local")
                    .is_ok(),
                allowed
            );
        }
    }
}
