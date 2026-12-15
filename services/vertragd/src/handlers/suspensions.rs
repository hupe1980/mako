//! Operator reconciliation of a reviewed suspension.

use super::{Ctx, authorize};
use crate::konto::reconciliation::{Link, Reconciliation, link_case};
use axum::Extension;
use mako_service::{
    ApiError, ApiResult, Json,
    cedar::CedarEnforcer,
    http::Upstream,
    oidc::{Claims, OidcVerifier},
};
use std::sync::Arc;

/// Associate an existing dunning case and refresh the original order and its lifts.
#[utoipa::path(post,path="/api/v1/konto/suspensions/reconcile",tag="vertraege",request_body=Link,
responses((status=200,description="Verified execution times in Unix seconds, null while outstanding",body=Reconciliation),
(status=403,description="Authenticated suspension operator required"),
(status=409,description="The case or evidence does not match the reviewed item")))]
#[must_use = "return the verified case status"]
pub async fn reconcile(
    claims: Claims,
    Extension(ctx): Extension<Arc<Ctx>>,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(verifier): Extension<OidcVerifier>,
    Json(link): Json<Link>,
) -> ApiResult<Json<Reconciliation>> {
    authorize(&enforcer, &claims, "reconcile-suspension", ctx.tenant())?;
    if verifier.is_disabled() || verifier.is_demo() || claims.sub().trim().is_empty() {
        return Err(ApiError::Forbidden);
    }
    let cfg = &ctx.cfg;
    let Some(token) = crate::konto::evidence_token(cfg) else {
        return Err(ApiError::unavailable(
            "Supplier evidence reader is not configured",
        ));
    };
    let api = Upstream::new(
        "accountingd",
        &cfg.accountingd_url,
        Some(token.to_owned().into()),
        ctx.http.clone(),
    );
    link_case(
        &ctx.pool,
        ctx.tenant(),
        &cfg.lf_mp_id,
        claims.sub(),
        &link,
        &api,
    )
    .await
    .map(Json)
}
