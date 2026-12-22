//! GDPR Art. 17 right to erasure.
//!
//! `meter_reads` lives in meterstore's append-only tiered store (hot PostgreSQL +
//! cold Iceberg), which cannot rewrite settled history in place. Erasure therefore
//! works by destroying the **subject mapping** (pseudonymisation, § 12.4 of the
//! meterstore model): each MaLo is enrolled as an erasure subject at ingest, and
//! Art. 17 deletes that mapping — the readings survive in both tiers but their link
//! to the erased MaLo is gone, so they are unattributable everywhere at once, with
//! no external Parquet-rewrite step to schedule.
//!
//! The registry commits the receipt, pseudonymisation of retained Belege and
//! deletion of operational rows with the destruction of every retention epoch.

use super::*;
use crate::calendar::as_timestamp;

/// The operator comes from the authenticated request.
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GdprErasureRequest {
    /// Human-readable reason for erasure (required for the audit trail).
    reason: String,
}

/// Erase the tenant's MaLo mappings and record the authenticated operator.
/// Retry after a registry failure to finish unlinking the readings.
#[utoipa::path(
    delete,
    path = "/api/v1/gdpr/erasure/{malo_id}",
    tag = "gdpr",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = GdprErasureRequest, description = "Erasure reason. The operator is the authenticated subject."),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 422, description = "Invalid erasure request", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn post_gdpr_erasure(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Json(req): Json<GdprErasureRequest>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "write-gdpr-erasure", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    if malo_id.parse::<metering::MaloId>().is_err() {
        return ApiError::bad_request("invalid MaLo-ID").into_response();
    }
    let operator = claims.sub();
    if operator.trim().is_empty() {
        return ApiError::forbidden("erasure requires an authenticated subject").into_response();
    }
    if req.reason.trim().is_empty() {
        return ApiError::bad_request("an erasure reason is required for the audit trail")
            .into_response();
    }

    let store = state.repo.store();
    let Some(registry) = store.subject_registry() else {
        return ApiError::internal(anyhow::anyhow!("missing subject registry")).into_response();
    };
    let natural_id = crate::store::subject_natural_id(resource_tenant, &malo_id);
    let result = registry
        .erase_all_with(
            &natural_id,
            &req.reason,
            operator,
            metering::prelude::Timestamp::now(),
            |records| {
                let subjects: Vec<_> = records
                    .iter()
                    .filter_map(|row| row.subject.clone())
                    .collect();
                let pseudonym = belege_pseudonym(&subjects);
                erasure_statements(&malo_id, resource_tenant, &req.reason, operator, &pseudonym)
            },
        )
        .await;
    let subject_unlinked = match result {
        Ok(records) => records.iter().any(|row| row.subject.is_some()),
        Err(error) => return ApiError::internal(error).into_response(),
    };

    tracing::info!(subject_unlinked, "edmd: GDPR Art. 17 erasure completed");

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "malo_id":          malo_id,
            "status":           "erased",
            "subject_unlinked": subject_unlinked,
            "mechanism":        "meterstore subject-registry pseudonymisation (append-only tiers)",
            "legal_basis":      "DSGVO Art. 17; Art. 17 Abs. 3 lit. b for the retained \
                                 Buchungsbelege (§ 147 Abs. 1 AO)",
            "pseudonymised": [
                "zsg_conversion_log", "meter_read_corrections",
                "substitute_value_log", "meter_data_receipts", "ablese_auftraege",
                "gas_quality_data",
            ],
            "deleted": [
                "meter_billing_periods", "quality_assessments",
                "estimated_read_confirmations", "late_delivery_effects", "direct_push_sessions",
                "smgw_sessions", "cls_compliance_issues", "delivery_surveillance",
                "smgw_cert_expiry_alerts", "virtual_meter_configs",
            ],
            "audit_note": "Subject mapping destroyed — readings survive in both tiers, in the \
                           authoritative store and the ESA Typ-2 one alike, and the § 147 AO \
                           trail survives in edmd, but none of them identifies the MaLo. \
                           Derived and operational rows deleted outright.",
            // The reading this erasure was performed under.
            "policy": state.physische_loeschung,
        })),
    )
        .into_response()
}

fn erasure_statements(
    malo_id: &str,
    resource_tenant: &str,
    reason: &str,
    operator: &str,
    pseudonym: &str,
) -> meterstore::Result<Vec<meterstore::ApplicationStatement>> {
    use meterstore::ApplicationStatement;
    let mut statements = Vec::new();
    // Record the erasure request (idempotent).
    statements.push(
        ApplicationStatement::new(
            r"INSERT INTO gdpr_deletions (malo_id, tenant, reason, authorized_by, requested_at)
              VALUES ($1, $2, $3, $4, now())
              ON CONFLICT (malo_id, tenant) DO UPDATE
                  SET reason        = EXCLUDED.reason,
                      authorized_by = EXCLUDED.authorized_by,
                      requested_at  = now()",
        )?
        .bind(malo_id)
        .bind(resource_tenant)
        .bind(reason)
        .bind(operator),
    );

    /// Rewrite `malo_id` to the pseudonym. A Buchungsbeleg is never deleted
    /// here, mapping or not: § 147 Abs. 1 Nr. 4 AO keeps it for eight years
    /// (Abs. 3), and Art. 17 Abs. 3 lit. b DSGVO exempts exactly that duty.
    macro_rules! pseudonymise {
        ($table:literal) => {
            statements.push(
                ApplicationStatement::new(concat!(
                    "UPDATE ",
                    $table,
                    " SET malo_id = $1 WHERE malo_id = $2 AND tenant = $3"
                ))?
                .bind(pseudonym)
                .bind(malo_id)
                .bind(resource_tenant),
            )
        };
    }

    macro_rules! purge {
        ($table:literal) => {
            statements.push(
                ApplicationStatement::new(concat!(
                    "DELETE FROM ",
                    $table,
                    " WHERE malo_id = $1 AND tenant = $2"
                ))?
                .bind(malo_id)
                .bind(resource_tenant),
            )
        };
    }

    // Buchungsbeleg-bearing: the values must survive, the identity must not.
    //
    // The Zählerstandsgang itself is **not** here. It is a meterstore point
    // table with its own `subject_ref`, so destroying the subject mapping
    // unlinks it in both tiers exactly as it unlinks the intervals — the same
    // mechanism, not a second one. `zsg_conversion_log` stays: it says why a
    // given quarter-hour has no measured value, which is the other half of a
    // § 60 Abs. 1 substitution's justification, and it is an edmd audit table
    // rather than a measurement.
    pseudonymise!("zsg_conversion_log");
    pseudonymise!("meter_read_corrections");
    pseudonymise!("substitute_value_log");
    pseudonymise!("meter_data_receipts");
    pseudonymise!("ablese_auftraege");
    pseudonymise!("gas_quality_data");

    // Derived, operational, or device administration — no retention duty.
    purge!("meter_billing_periods");
    purge!("quality_assessments");
    purge!("estimated_read_confirmations");
    purge!("late_delivery_effects");
    purge!("direct_push_sessions");
    purge!("smgw_sessions");
    purge!("cls_compliance_issues");
    purge!("delivery_surveillance");
    purge!("smgw_cert_expiry_alerts");

    // The derived MaLo and the source MaLos both establish a subject link.
    // Surviving peers keep only the dates when the removed rules influenced
    // their credits. An explicit weight or fraction naming an erased MeLo
    // must be scrubbed even if its plant never registered that participant.
    statements.push(ApplicationStatement::new(
            r"WITH removed AS (
                 DELETE FROM virtual_meter_configs WHERE tenant = $2 AND
                    (virtual_malo_id = $1 OR jsonb_path_exists(rule_json, '$.** ? (@ == $mid)',
                                                              jsonb_build_object('mid', $1::text)))
                 RETURNING id, virtual_malo_id, rule_type, rule_json, valid_from, valid_to
               ), subject_melos AS (
                 SELECT array_agg(DISTINCT source.key) AS ids
                 FROM removed CROSS JOIN LATERAL jsonb_each_text(rule_json->rule_type->'sources') source
                 WHERE source.value = $1 OR (virtual_malo_id = $1 AND source.key = rule_json->'COMMUNITY_SHARE'->>'tenant')
               ), gaps AS (
                 SELECT rule_json->'COMMUNITY_SHARE'->>'plant' AS plant,
                        COALESCE(range_agg(daterange(valid_from, LEAST(COALESCE(valid_to, heute()), heute()), '[]'))
                                 FILTER (WHERE valid_from <= heute()), datemultirange()) AS days
                 FROM removed WHERE rule_type = 'COMMUNITY_SHARE' GROUP BY 1
               ), affected AS (
                 SELECT peer.id, gaps.days, subject_melos.ids,
                        COALESCE((peer.rule_json #> '{COMMUNITY_SHARE,members}') ?| subject_melos.ids, false) OR
                        EXISTS (SELECT 1 FROM jsonb_array_elements(peer.rule_json #> '{COMMUNITY_SHARE,additional_plants}') p
                                WHERE (p->'members') ?| subject_melos.ids OR (p #> '{key,fractions}') ?| subject_melos.ids
                                   OR (p #> '{key,weights}') ?| subject_melos.ids) AS affected_plants,
                        CASE WHEN (peer.rule_json->'COMMUNITY_SHARE'->'key'->'fractions') ?| subject_melos.ids THEN 'fractions'
                             WHEN (peer.rule_json->'COMMUNITY_SHARE'->'key'->'weights') ?| subject_melos.ids THEN 'weights'
                        END AS key_field
                 FROM virtual_meter_configs peer CROSS JOIN subject_melos
                 LEFT JOIN gaps ON peer.rule_json->'COMMUNITY_SHARE'->>'plant' = gaps.plant
                 WHERE peer.tenant = $2 AND peer.rule_type = 'COMMUNITY_SHARE'
                   AND NOT EXISTS (SELECT 1 FROM removed WHERE removed.id = peer.id)
               ), scrubbed AS (
                 SELECT peer.id, CASE WHEN affected.affected_plants THEN peer.rule_json #- '{COMMUNITY_SHARE,additional_plants}' #- '{COMMUNITY_SHARE,members}'
                         ELSE peer.rule_json END AS document FROM virtual_meter_configs peer JOIN affected USING (id)
               )
               UPDATE virtual_meter_configs AS peer
               SET rule_json = CASE WHEN affected.key_field IS NULL THEN scrubbed.document ELSE
                      jsonb_set(scrubbed.document, ARRAY['COMMUNITY_SHARE','key',affected.key_field],
                                (peer.rule_json #> ARRAY['COMMUNITY_SHARE','key',affected.key_field]) - affected.ids)
                   END,
                   sharing_unavailable = peer.sharing_unavailable
                      + CASE WHEN affected.affected_plants OR affected.key_field IS NOT NULL THEN datemultirange(daterange(peer.valid_from, peer.valid_to, '[]'))
                             ELSE affected.days * datemultirange(daterange(peer.valid_from, peer.valid_to, '[]'))
                        END
               FROM affected JOIN scrubbed USING (id) WHERE affected.id = peer.id AND peer.tenant = $2
                 AND (affected.affected_plants OR affected.key_field IS NOT NULL OR daterange(peer.valid_from, peer.valid_to, '[]') && affected.days)",
        )?
        .bind(malo_id)
        .bind(resource_tenant)
    );

    Ok(statements)
}

/// The reference an erasure rewrites the Buchungsbelege' `malo_id` to.
///
/// Any of the erased references does: none of them resolves to a person any
/// more, and the rows were already linked to one another by the MaLo-ID this
/// replaces. The oldest epoch comes first, so the last is the most recent one —
/// the token matching the epoch the surviving rows mostly carry.
///
/// A MaLo with no mapping — Belege written for it while no reading was ever
/// stored, or a deployment without a subject registry — has no reference to
/// reuse. It gets a freshly minted one instead, written nowhere but into the
/// rewritten rows, so it links them to one another and to no one else.
fn belege_pseudonym(subjects: &[meterstore::erasure::SubjectRef]) -> String {
    subjects.last().map_or_else(
        || format!("erased-unmapped-{}", uuid::Uuid::new_v4()),
        |s| s.as_str().to_owned(),
    )
}

#[cfg(test)]
mod pseudonym_tests {
    use super::belege_pseudonym;

    /// Without a mapping the Belege still get a pseudonym — the rows are
    /// rewritten, never deleted — and it is one nobody can recompute from the
    /// MaLo-ID: two erasures of nothing mint two different ones.
    #[test]
    fn an_unmapped_malo_gets_a_fresh_unlinkable_pseudonym() {
        let a = belege_pseudonym(&[]);
        let b = belege_pseudonym(&[]);
        assert_ne!(a, b, "the pseudonym must not be derivable from the request");
        assert!(!a.contains("51238696012"));
        assert!(a.starts_with("erased-unmapped-"), "{a}");
    }
}

/// `GET /api/v1/gdpr/erasures`
///
/// The erasure audit trail — proof that erasures happened, and that the
/// § 60 Abs. 6 MsbG sweep is running.
///
/// "We deleted it" is not evidence. The trail records when, why, by whom, and
/// which duty each erasure discharged; it deliberately holds **no** natural
/// identifier, since that is the thing being erased. A subject reference is
/// named where one existed — absent for a request that arrived before any
/// reading did, which leaves a suppression tombstone and no linkage to destroy.
///
/// The two triggers read in opposite directions and are therefore separable:
/// a quarter with no `request` rows is an ordinary quarter, while a quarter with
/// no `retention` rows is a sweep that has stopped running. Summed into one
/// list, a deployment whose sweep had silently died but which handled the
/// occasional Art. 17 request would look like one whose sweep was working.
///
/// Query: `since` / `until` (RFC 3339, half-open), `trigger`
/// (`request` | `retention`), `limit`. The registry refuses a backwards period
/// or a non-positive limit rather than answering with an empty list — which
/// would read as "nothing was erased", the one answer an audit query must not
/// give by accident.
///
/// **Cedar action**: `read-gdpr-erasures` — the trail names no person, but it is
/// the compliance record of an irreversible action, so it carries the audience
/// that may perform one rather than every reader of the tenant's data.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ErasureTrailQuery {
    since: Option<String>,
    until: Option<String>,
    trigger: Option<String>,
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/v1/gdpr/erasures",
    tag = "gdpr",
    params(ErasureTrailQuery),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_gdpr_erasures(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    axum::extract::Query(q): axum::extract::Query<ErasureTrailQuery>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-gdpr-erasures", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    fn instant(field: &str, raw: &str) -> Result<OffsetDateTime, String> {
        OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
            .map_err(|e| format!("{field} must be an RFC 3339 instant: {e}"))
    }

    let mut query = meterstore::ErasureQuery::new();
    let parsed = (|| -> Result<(), String> {
        if let Some(raw) = q.since.as_deref() {
            query = query.since(as_timestamp(instant("since", raw)?).map_err(|e| e.to_string())?);
        }
        if let Some(raw) = q.until.as_deref() {
            query = query.until(as_timestamp(instant("until", raw)?).map_err(|e| e.to_string())?);
        }
        if let Some(raw) = q.trigger.as_deref() {
            query = query.trigger(raw.parse().map_err(|e: meterstore::Error| e.to_string())?);
        }
        if let Some(limit) = q.limit {
            query = query.limit(limit);
        }
        Ok(())
    })();
    if let Err(detail) = parsed {
        return ApiError::bad_request(detail).into_response();
    }

    let Some(registry) = state.repo.store().subject_registry() else {
        return ApiError::internal(anyhow::anyhow!(
            "the meter store carries no subject registry"
        ))
        .into_response();
    };
    match registry.erasures(&query).await {
        Ok(records) => {
            let rows: Vec<_> = records
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "subject_ref": r.subject.as_ref().map(|s| s.as_str()),
                        "epoch":       r.epoch(),
                        "erased_at":   r.erased_at.to_string(),
                        "reason":      r.reason,
                        "actor":       r.actor,
                        "trigger":     r.trigger.as_str(),
                        "lifted":      r.lifted.as_ref().map(|l| serde_json::json!({
                            "at":     l.at.to_string(),
                            "actor":  l.actor,
                            "reason": l.reason,
                        })),
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(serde_json::json!({ "erasures": rows })),
            )
                .into_response()
        }
        Err(e) => {
            ApiError::internal(anyhow::Error::new(e).context("edmd: erasure trail query failed"))
                .into_response()
        }
    }
}
