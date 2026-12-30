//! `GET /api/v1/pricat/{nb_mp_id}/history` — the published versions of an NB's
//! Preisblatt Netznutzung.

use mako_service::ApiError;
use std::sync::Arc;

use axum::{Extension, extract::Path, response::IntoResponse};
use mako_markt::repository::PriCatVersion;
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{Claims, Tenant};

// ── Type alias ───────────────────────────────────────────────────────────────

/// The PRICAT repo extension type injected via Axum `Extension`.
/// Re-exported from `preisblatt` as a shared alias — both handlers use the same
/// `Arc<PgPriCatRepository>` extension.
pub use super::preisblatt::PriCatRepoExt;

// ── DTOs ─────────────────────────────────────────────────────────────────────

/// One entry in the PRICAT version history list.
#[derive(Debug, Serialize, ToSchema)]
pub struct PriCatVersionSummary {
    pub id: Uuid,
    pub nb_mp_id: String,
    /// Start of validity period (ISO 8601 date).
    pub valid_from: String,
    /// End of validity period, or `null` for open-ended.
    pub valid_to: Option<String>,
    pub bo4e_version: String,
    pub source: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: time::OffsetDateTime,
}

impl From<&PriCatVersion> for PriCatVersionSummary {
    fn from(v: &PriCatVersion) -> Self {
        let fmt_date =
            |d: time::Date| format!("{:04}-{:02}-{:02}", d.year(), d.month() as u8, d.day());
        Self {
            id: v.id,
            nb_mp_id: v.nb_mp_id.clone(),
            valid_from: fmt_date(v.valid_from),
            valid_to: v.valid_to.map(fmt_date),
            bo4e_version: v.bo4e_version.clone(),
            source: v.source.to_string(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `GET /api/v1/pricat/{nb_mp_id}/history`
///
/// Returns all versioned PRICAT snapshots for the given NB GLN, newest first.
#[utoipa::path(
    get,
    path = "/api/v1/pricat/{nb_mp_id}/history",
    params(
        ("nb_mp_id" = String, Path, description = "NB GLN (13-digit BDEW/DVGW code)"),
    ),
    responses(
        (status = 200, description = "PRICAT version history", body = Vec<PriCatVersionSummary>),
        (status = 403, description = "Forbidden"),
    ),
)]
pub async fn get_pricat_history(
    Extension(repo): Extension<PriCatRepoExt>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    claims: Claims,
    Path(nb_mp_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-pricat", &tenant)
        .is_err()
    {
        return ApiError::forbidden("access denied").into_response();
    }

    match repo.list_versions(&nb_mp_id, &tenant).await {
        Ok(versions) => {
            let summaries: Vec<PriCatVersionSummary> =
                versions.iter().map(PriCatVersionSummary::from).collect();
            Json(summaries).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}
