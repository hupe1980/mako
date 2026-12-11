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
//! edmd's own tables are handled by what they are, in one transaction that
//! commits before the mapping is destroyed, so an Art. 17 request completes
//! whole or stays open: a failure after that commit leaves the request recorded
//! and the mapping in place, and re-running it — every step is idempotent —
//! finishes it. The Buchungsbelege among them — corrections, the substitute-value
//! log, receipts, reading orders, gas quality data and the ZSG conversion log —
//! are kept and their `malo_id` rewritten to a reference that resolves to no
//! one; the derived and operational ones (billing-period cache, quality
//! assessments, sessions, alerts, virtual meter configuration) carry no
//! retention duty and are deleted outright. A partial erasure reported as success would close
//! the request while personal data survived, indistinguishable from a MaLo that
//! legitimately held nothing.

use super::*;
use crate::calendar::as_timestamp;

/// `DELETE /api/v1/gdpr/erasure/{malo_id}`
///
/// Executes GDPR Art. 17 right-to-erasure for a MaLo.
///
/// ## What this does
///
/// 1. Records the erasure request in `gdpr_deletions` (idempotent on
///    `malo_id + tenant`), and handles edmd's own tables (3.) in the same
///    transaction.
/// 2. After that commit, destroys every one of the MaLo's subject mappings in
///    meterstore's registry ([`SubjectRegistry::erase_all`], in the registry's
///    own transaction — meterstore owns its pool) — the intervals, the ESA Typ-2 values
///    and the Zählerstandsgang become unattributable in both tiers at once. One
///    registry spans the catalog's tables, so this is one destruction rather
///    than three, and one call covers every retention epoch the identifier is
///    still linked in. A MaLo with no mapping (never stored, or already erased)
///    is not an error: with `[privacy] erasure_secret` configured the tombstone
///    is still written, so a request that arrived before the delivery did is
///    honoured and the later delivery refused.
/// 3. Rewrites `malo_id` to the (now unmapped) subject reference in every table
///    whose rows are Buchungsbelege — `zsg_conversion_log`,
///    `meter_read_corrections`, `substitute_value_log`, `meter_data_receipts`,
///    `ablese_auftraege`, `gas_quality_data` — and deletes the derived,
///    operational and device tables outright. A MaLo with no mapping has no
///    subject reference to rewrite to, so its Belege get a freshly minted one
///    that is recorded nowhere: they survive, unattributable, and are never
///    deleted. Tenant-scoped throughout.
///
/// ## Regulatory basis
///
/// DSGVO Art. 17 — and § 60 Abs. 6 MsbG, which is a *deletion* duty, not a
/// retention one: personal Messwerte must be deleted or anonymized (§ 52
/// Abs. 3 Satz 2 MsbG) at latest three years after the end of the calendar
/// year they were collected in. Destroying the subject mapping is exactly that
/// anonymization: the values remain for § 147 AO reconciliation (billed data
/// is a Buchungsbeleg, 8 years) but no longer identify anyone.
///
/// **Cedar action**: `write-gdpr-erasure` — erasure is irreversible, so it is
/// gated by its own action rather than the general write permission.
///
/// [`SubjectRegistry::erase_all`]: meterstore::SubjectRegistry::erase_all
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GdprErasureRequest {
    /// Human-readable reason for erasure (required for the audit trail).
    reason: String,
    /// Operator identity who authorized the erasure.
    authorized_by: String,
}

#[utoipa::path(
    delete,
    path = "/api/v1/gdpr/erasure/{malo_id}",
    tag = "gdpr",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "A `GdprErasureRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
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

    if req.reason.trim().is_empty() {
        return ApiError::bad_request("an erasure reason is required for the audit trail")
            .into_response();
    }

    let store = state.repo.store();
    let pool = state.repo.pool();

    // Enumerate the mappings first (a plain read). An empty result means the MaLo
    // was never stored or was already erased — there is nothing to unlink, but
    // the request is still recorded, and with a suppression key configured the
    // erasure below still writes the tombstone that refuses a later delivery.
    //
    // **One mapping per collection year.** § 60 Abs. 6 MsbG comes due per value,
    // so `meterstore` mints a subject reference per retention epoch and a MaLo
    // that fed in for a decade has ten of them. An Art. 17 request is about the
    // person rather than a year, so all of them go in one call rather than the
    // registry being probed year by year — a probe one year short reports a
    // subject as fully erased while a mapping survives.
    let natural_id = crate::store::subject_natural_id(resource_tenant, &malo_id);
    let now = OffsetDateTime::now_utc();

    // The references the erasure will destroy, read first: edmd's Belege are
    // rewritten to a pseudonym derived from them, in edmd's transaction, before
    // the registry destroys the mapping in its own.
    let subjects: Vec<meterstore::erasure::SubjectRef> = match store.subject_registry() {
        Some(reg) => match reg.references(&natural_id).await {
            Ok(refs) => refs,
            Err(e) => {
                tracing::error!(malo_id = %malo_id, error = %e, "edmd: GDPR erasure could not read the subject references");
                return ApiError::internal(e).into_response();
            }
        },
        None => Vec::new(),
    };

    // edmd's own steps run in one transaction and commit before the mapping is
    // destroyed.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::error!(malo_id = %malo_id, error = %e, "edmd: GDPR erasure could not begin");
            return ApiError::internal(e).into_response();
        }
    };

    /// Abort the erasure, naming the step that failed.
    macro_rules! erasure_step {
        ($step:literal, $expr:expr) => {
            match $expr {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(
                        malo_id = %malo_id, step = $step, error = %e,
                        "edmd: GDPR Art. 17 erasure failed — rolled back"
                    );
                    return ApiError::internal(e).into_response();
                }
            }
        };
    }

    // 1. Record the erasure request (idempotent).
    erasure_step!(
        "record_request",
        sqlx::query(
            r"INSERT INTO gdpr_deletions (malo_id, tenant, reason, authorized_by, requested_at)
              VALUES ($1, $2, $3, $4, now())
              ON CONFLICT (malo_id, tenant) DO UPDATE
                  SET reason        = EXCLUDED.reason,
                      authorized_by = EXCLUDED.authorized_by,
                      requested_at  = now()",
        )
        .bind(&malo_id)
        .bind(resource_tenant)
        .bind(&req.reason)
        .bind(&req.authorized_by)
        .execute(&mut *tx)
        .await
    );

    // 3. Every other table that keys rows on this MaLo. Unlinking the reading
    //    store alone left the MaLo-ID — and, in four of these, register readings
    //    and corrected kWh values beside it — in plain text, so the "erased"
    //    subject stayed identifiable in edmd\'s own database. Each table is
    //    handled by what it is:
    //
    //    - **Pseudonymised** where the row is a Buchungsbeleg. § 147 Abs. 1 AO
    //      requires it kept and Art. 17 Abs. 3 lit. b DSGVO exempts exactly that;
    //      rewriting `malo_id` to the (now unmapped) subject reference satisfies
    //      both, the same way the readings themselves are handled.
    //    - **Deleted** where the row is derived, operational, or device
    //      administration, and carries no retention duty of its own.
    //
    //    A MaLo-ID is not unique across tenants, so every statement is
    //    tenant-scoped.
    let pseudonym = belege_pseudonym(&subjects);

    /// Rewrite `malo_id` to the pseudonym. A Buchungsbeleg is never deleted
    /// here, mapping or not: § 147 Abs. 1 Nr. 4 AO keeps it for eight years
    /// (Abs. 3), and Art. 17 Abs. 3 lit. b DSGVO exempts exactly that duty.
    macro_rules! pseudonymise {
        ($step:literal, $table:literal) => {
            erasure_step!(
                $step,
                sqlx::query(concat!(
                    "UPDATE ",
                    $table,
                    " SET malo_id = $1 WHERE malo_id = $2 AND tenant = $3"
                ))
                .bind(&pseudonym)
                .bind(&malo_id)
                .bind(resource_tenant)
                .execute(&mut *tx)
                .await
            )
        };
    }

    macro_rules! purge {
        ($step:literal, $table:literal) => {
            erasure_step!(
                $step,
                sqlx::query(concat!(
                    "DELETE FROM ",
                    $table,
                    " WHERE malo_id = $1 AND tenant = $2"
                ))
                .bind(&malo_id)
                .bind(resource_tenant)
                .execute(&mut *tx)
                .await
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
    pseudonymise!("pseudonymise_zsg_log", "zsg_conversion_log");
    pseudonymise!("pseudonymise_corrections", "meter_read_corrections");
    pseudonymise!("pseudonymise_substitute_log", "substitute_value_log");
    pseudonymise!("pseudonymise_receipts", "meter_data_receipts");
    pseudonymise!("pseudonymise_reading_orders", "ablese_auftraege");
    pseudonymise!("pseudonymise_gas_quality", "gas_quality_data");

    // Derived, operational, or device administration — no retention duty.
    purge!("delete_billing_periods", "meter_billing_periods");
    purge!("delete_quality_assessments", "quality_assessments");
    purge!("delete_confirmations", "estimated_read_confirmations");
    purge!("delete_push_sessions", "direct_push_sessions");
    purge!("delete_smgw_sessions", "smgw_sessions");
    purge!("delete_cls_compliance_issues", "cls_compliance_issues");
    purge!("delete_delivery_surveillance", "delivery_surveillance");
    purge!("delete_cert_expiry_alerts", "smgw_cert_expiry_alerts");

    // The derived MaLo and the source MaLos both establish a subject link.
    // Surviving peers keep only the dates when the removed rules influenced
    // their credits. An explicit weight or fraction naming an erased MeLo
    // must be scrubbed even if its plant never registered that participant.
    erasure_step!(
        "delete_virtual_meter_configs",
        sqlx::query(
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
        )
        .bind(&malo_id)
        .bind(resource_tenant)
        .execute(&mut *tx)
        .await
    );

    erasure_step!("commit", tx.commit().await);

    // 2. Destroy the subject linkage (pseudonymisation) in the registry's own
    //    transaction. One call for the identifier rather than one per
    //    reference: it unlinks every epoch and, where a suppression key is
    //    configured, records the tombstone even for an identifier this
    //    deployment holds no mapping for — a request that arrived before the
    //    delivery did is honoured rather than lost.
    let Ok(meter_now) = as_timestamp(now) else {
        return ApiError::internal(anyhow::anyhow!("clock outside metering calendar"))
            .into_response();
    };
    let subject_unlinked = match store.subject_registry() {
        Some(reg) => match reg
            .erase_all(&natural_id, &req.reason, &req.authorized_by, meter_now)
            .await
        {
            Ok(erased) => erased.iter().any(|r| r.subject.is_some()),
            Err(e) => {
                tracing::error!(
                    malo_id = %malo_id, step = "erase_subject", error = %e,
                    "edmd: GDPR Art. 17 erasure recorded but the mapping is intact — re-run it"
                );
                return ApiError::internal(e).into_response();
            }
        },
        None => false,
    };

    tracing::info!(
        malo_id,
        subject_unlinked,
        authorized_by = %req.authorized_by,
        "edmd: GDPR Art. 17 erasure completed"
    );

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
                "estimated_read_confirmations", "direct_push_sessions",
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
