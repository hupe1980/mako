//! Operator imports of THE ContinuousBalancing v0.9 (§ 9.3 of the BKM guide, p. 62).

use hydrogen_market_messages::{Balance, Data};
use std::sync::Arc;

use axum::{Extension, extract::Path};
use mako_service::{ApiError, ApiResult, Json, oidc::Claims};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    config::NetzbilanzConfig,
    handlers::{Authz, authorize},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartiesConfig {
    pub sender: String,
    pub recipient: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportFile {
    /// Original JSON text preserves exact numeric quantities across the browser boundary.
    document: String,
}

#[derive(Serialize, ToSchema)]
pub struct Receipt {
    id: Uuid,
}

// Bound expansion on import. PostgreSQL may return the same number in a longer plain notation.
fn supported_quantity(raw: &str) -> bool {
    raw.len() <= 128
        && raw.split_once(['e', 'E']).is_none_or(|(_, exponent)| {
            exponent
                .parse::<i32>()
                .is_ok_and(|v| v.unsigned_abs() <= 128)
        })
}

fn invalid() -> ApiError {
    ApiError::unprocessable("Invalid ContinuousBalancing v0.9 document")
        .with_code("invalid_hydrogen_balance")
}

fn settings(cfg: &NetzbilanzConfig) -> ApiResult<&PartiesConfig> {
    cfg.hydrogen.as_ref().ok_or_else(|| {
        ApiError::not_found("Hydrogen balance review is disabled").with_code("hydrogen_disabled")
    })
}

/// Import one operator-supplied ContinuousBalancing v0.9 snapshot.
#[utoipa::path(post, path="/api/v1/hydrogen/balances", request_body=ImportFile,
    responses((status=200, description="Receipt for the imported revision", body=Receipt),
    (status=401, body=ApiError), (status=403, body=ApiError), (status=404, body=ApiError),
    (status=409, description="Conflicting revision", body=ApiError),
    (status=413, body=ApiError), (status=422, body=ApiError)))]
pub async fn import(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<NetzbilanzConfig>>,
    Json(file): Json<ImportFile>,
) -> ApiResult<Json<Receipt>> {
    authorize(&cedar, &claims, "review-hydrogen-balance", &cfg.tenant)?;
    let config = settings(&cfg)?;
    if file.document.len() > 1_048_576 {
        return Err(ApiError::payload_too_large("Balance file exceeds 1 MiB")
            .with_code("hydrogen_file_too_large"));
    }
    let balance = Balance::parse(&file.document).map_err(|error| match error {
        hydrogen_market_messages::Error::ZeroCumulativeCauser => {
            ApiError::unprocessable("A zero cumulative balance requires Helper")
                .with_code("hydrogen_zero_balance_causer")
        }
        _ => invalid(),
    })?;
    if balance.balancing_data.internal_account.len() > 512
        || balance
            .balancing_data
            .balancing_figures
            .iter()
            .flat_map(|f| &f.values)
            .any(|period| !supported_quantity(&period.quantity))
    {
        return Err(invalid());
    }
    if balance.parties.sender.partner_code != config.sender
        || balance.parties.recipient.partner_code != config.recipient
    {
        return Err(ApiError::Forbidden);
    }
    let id = store(
        &pool,
        &cfg.tenant,
        config,
        &balance.balancing_data,
        &file.document,
    )
    .await?;
    Ok(Json(Receipt { id }))
}

async fn store(
    pool: &PgPool,
    tenant: &str,
    config: &PartiesConfig,
    data: &Data,
    document: &str,
) -> ApiResult<Uuid> {
    let mut tx = pool.begin().await?;
    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO hydrogen_balances (tenant, id, sender, recipient, cluster, account, as_of, payload)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::jsonb)
         ON CONFLICT (tenant,sender,recipient,cluster,account,as_of) DO NOTHING",
    )
    .bind(tenant)
    .bind(id)
    .bind(&config.sender)
    .bind(&config.recipient)
    .bind(&data.cluster_id)
    .bind(&data.internal_account)
    .bind(&data.as_of_date)
    .bind(document)
    .execute(&mut *tx)
    .await?;
    let id = if inserted.rows_affected() == 1 {
        id
    } else {
        sqlx::query_scalar(
            "SELECT id FROM hydrogen_balances
             WHERE tenant=$1 AND sender=$2 AND recipient=$3
               AND cluster=$4 AND account=$5 AND as_of=$6 AND payload=$7::text::jsonb",
        )
        .bind(tenant)
        .bind(&config.sender)
        .bind(&config.recipient)
        .bind(&data.cluster_id)
        .bind(&data.internal_account)
        .bind(&data.as_of_date)
        .bind(document)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            ApiError::conflict("Different contents for the same balance revision")
                .with_code("hydrogen_revision_conflict")
        })?
    };
    tx.commit().await?;
    Ok(id)
}

/// Read a balance receipt with exact kWh quantities encoded as strings.
#[utoipa::path(get, path="/api/v1/hydrogen/balances/{id}", params(("id"=Uuid,Path)),
    responses((status=200, body=Balance), (status=401, body=ApiError), (status=403, body=ApiError), (status=404, body=ApiError)))]
pub async fn get(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<NetzbilanzConfig>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Balance>> {
    authorize(&cedar, &claims, "review-hydrogen-balance", &cfg.tenant)?;
    let config = settings(&cfg)?;
    let payload: String = sqlx::query_scalar(
        "SELECT payload::text FROM hydrogen_balances
         WHERE tenant=$1 AND sender=$2 AND recipient=$3 AND id=$4",
    )
    .bind(&cfg.tenant)
    .bind(&config.sender)
    .bind(&config.recipient)
    .bind(id)
    .fetch_optional(&pool)
    .await?
    .ok_or_else(|| {
        ApiError::not_found("Balance receipt not found").with_code("hydrogen_balance_not_found")
    })?;
    // A receipt reports the accepted document under the import rules in force at receipt time.
    let balance: Balance = serde_json::from_str(&payload).map_err(ApiError::internal)?;
    Ok(Json(balance))
}
