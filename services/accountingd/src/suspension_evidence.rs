//! Dunning case evidence from the frozen supplier orders and their market streams.

use crate::config::AccountingdConfig;
use axum::{Extension, extract::Path};
use mako_service::{ApiError, ApiResult, Json, cedar::CedarEnforcer, http::Upstream, oidc::Claims};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Case {
    malo_id: String,
    lf_mp_id: String,
    suspension_request: serde_json::Value,
    sperrauftrag_ce_id: String,
    restoration_request: Option<serde_json::Value>,
    entsperrauftrag_ce_id: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub struct Execution {
    tenant: String,
    process_id: Uuid,
    order_id: Uuid,
    malo_id: String,
    lf_mp_id: String,
    pid: u32,
    issued_at: i64,
    earliest_start: Option<i64>,
    executed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unfulfilled: Option<String>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct Evidence {
    suspension: Execution,
    restoration: Option<Execution>,
}

fn inconsistent() -> ApiError {
    ApiError::conflict("Execution evidence does not match the commissioned order")
        .with_code("supplier_order_mismatch")
}

impl Case {
    #[must_use = "verify the commissioned order"]
    async fn read(
        &self,
        api: &Upstream,
        tenant: &str,
        receipt: &str,
        request: &serde_json::Value,
        pid: u32,
    ) -> ApiResult<Execution> {
        let process = Uuid::parse_str(receipt).map_err(|_| inconsistent())?;
        let proof: Execution = api
            .json(api.get(&format!("/api/v1/processes/{process}/supplier-execution")))
            .await
            .map_err(|e| ApiError::upstream("makod", e))?
            .ok_or_else(inconsistent)?;
        let earliest = if pid == 17115 {
            let timestamp = request["earliest_start"]
                .as_str()
                .ok_or_else(inconsistent)?;
            Some(
                time::OffsetDateTime::parse(
                    timestamp,
                    &time::format_description::well_known::Rfc3339,
                )
                .map_err(|_| inconsistent())?
                .unix_timestamp(),
            )
        } else {
            None
        };
        if proof.issued_at > time::OffsetDateTime::now_utc().unix_timestamp()
            || proof.tenant != tenant
            || proof.malo_id != self.malo_id
            || proof.lf_mp_id != self.lf_mp_id
            || request["lf_mp_id"] != self.lf_mp_id
            || request["order_id"] != proof.order_id.to_string()
            || proof.process_id != process
            || proof.pid != pid
            || proof.earliest_start != earliest
            || (proof.unfulfilled.is_some() && proof.executed_at.is_some())
            || proof.executed_at.is_some_and(|t| {
                t < proof.issued_at
                    || earliest.is_some_and(|e| t < e)
                    || t > time::OffsetDateTime::now_utc().unix_timestamp()
            })
        {
            return Err(inconsistent());
        }
        Ok(proof)
    }
}

/// Read the sector evidence without issuing a market command.
#[utoipa::path(get,path="/api/v1/dunning/{id}/supplier-execution",tag="dunning",
params(("id"=Uuid,Path,description="Dunning case UUID")),
responses((status=200,description="Case-owned market orders and NB execution times in Unix seconds",body=Evidence),
(status=404,description="No commissioned order",body=ApiError),(status=409,description="Inconsistent order evidence",body=ApiError)))]
#[must_use = "return the verified evidence"]
pub async fn get(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(api): Extension<Option<Upstream>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Evidence>> {
    cedar
        .check(&claims.principal(), "read-books", &cfg.tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let Some(api) = api else {
        return Err(ApiError::unavailable(
            "Supplier order evidence is not configured",
        ));
    };

    read_case(&pool, &cfg.tenant, id, &api).await.map(Json)
}

#[must_use = "check the linked sector case"]
pub async fn read_case(
    pool: &PgPool,
    tenant: &str,
    id: Uuid,
    api: &Upstream,
) -> ApiResult<Evidence> {
    let case: Case = sqlx::query_as(
        "SELECT a.malo_id, a.mp_id AS lf_mp_id, d.suspension_request, d.sperrauftrag_ce_id,
                d.restoration_request, d.entsperrauftrag_ce_id
         FROM dunning_cases d JOIN accounts a ON a.tenant=d.tenant AND a.account_id=d.account_id
         WHERE d.tenant=$1 AND d.id=$2
           AND d.suspension_request IS NOT NULL AND d.sperrauftrag_ce_id IS NOT NULL",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| {
        ApiError::not_found("Commissioned suspension").with_code("suspension_not_commissioned")
    })?;
    let suspension = case
        .read(
            api,
            tenant,
            &case.sperrauftrag_ce_id,
            &case.suspension_request,
            17115,
        )
        .await?;
    if suspension.order_id != id {
        return Err(inconsistent());
    }
    let restoration = if let Some(receipt) = &case.entsperrauftrag_ce_id {
        let proof = case
            .read(
                api,
                tenant,
                receipt,
                case.restoration_request.as_ref().ok_or_else(inconsistent)?,
                17117,
            )
            .await?;
        if proof.order_id == id
            || proof.process_id == suspension.process_id
            || proof.executed_at.is_some_and(|t| Some(t) < suspension.executed_at)
            // ORDERS records the commissioning minute.
            || suspension.executed_at.is_none_or(|t| t.div_euclid(60) > proof.issued_at.div_euclid(60))
        {
            return Err(inconsistent());
        }
        Some(proof)
    } else {
        None
    };
    Ok(Evidence {
        suspension,
        restoration,
    })
}
