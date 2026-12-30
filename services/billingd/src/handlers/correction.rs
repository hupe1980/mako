//! Stornorechnung / Korrekturrechnung (§ 147 AO / GoBD).

use super::*;

// ── Stornorechnung / Korrekturrechnung ────────────────────────────────────────

/// Request body for `POST /api/v1/billing/{id}/correction`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CorrectionRequest {
    /// Human-readable reason for the correction (e.g. "Zählerstandskorrektur").
    pub reason: String,
    /// Re-rate the same issuer and period and issue both documents atomically.
    #[schema(value_type = Option<Object>)]
    pub replacement: Option<CalculateRequest>,
    /// Override the Stornorechnung's number. Absent — the normal case — takes
    /// the next number of the tenant's `ST` series.
    #[serde(default)]
    pub rechnungsnummer: Option<String>,
}

/// Whether a record may be reversed at all.
///
/// * a **correction** — the original is corrected again, not the Storno.
/// * an **already cancelled** record — its period is free; re-bill and correct
///   that invoice.
/// * a record that was **never issued**. `generated` means the risk gate
///   withheld the document *and its CloudEvent*, so `accountingd` booked no
///   DEBIT for it; crediting it would post an unbalanced CREDIT against
///   nothing. Nor is there anything to reverse — a draft is outside
///   `br_unique_original`'s overwrite guard, so the remedy is to bill the
///   period again ([`crate::pg::insert_billing_record`] replaces it) or to
///   release it and correct the issued invoice.
///
/// # Errors
///
/// A `409`/`422` naming which of the three it is.
fn ensure_correctable(is_correction: bool, outcome: &str) -> BillingResult<()> {
    if is_correction {
        return Err(BillingError::unprocessable(
            "CANNOT_CORRECT_A_CORRECTION",
            "cannot create a correction of a correction — correct the original record instead",
        ));
    }
    match outcome {
        "cancelled" => Err(BillingError::conflict(
            "ALREADY_CANCELLED",
            "this record is already cancelled — re-bill the period via \
             POST /api/v1/billing/{malo_id}/calculate and correct that invoice instead",
        )),
        "generated" => Err(BillingError::conflict(
            "NOT_YET_ISSUED",
            "this record has not been issued — the risk gate is still withholding it, so \
             there is no document to reverse and nothing has been booked for it. Re-bill \
             the period via POST /api/v1/billing/{malo_id}/calculate, which replaces the \
             draft, or release it via POST /api/v1/billing/{id}/release and correct the \
             issued invoice",
        )),
        _ => Ok(()),
    }
}

async fn check_cancelled<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    tenant: &str,
    id: Uuid,
) -> BillingResult<()> {
    let replacement: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM billing_records WHERE tenant=$1 AND replaces_record_id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(db)
    .await?;
    if let Some(replacement_id) = replacement {
        return Err(BillingError::conflict_with(
            "ALREADY_CANCELLED",
            "this invoice has a replacement",
            serde_json::json!({"replacement_id": replacement_id}),
        ));
    }
    ensure_correctable(false, "cancelled")
}

/// Reverse an issued invoice, optionally issuing its replacement in the same transaction.
#[utoipa::path(
    post,
    path = "/api/v1/billing/{id}/correction",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The billing record"),
    ),
    request_body(content = CorrectionRequest, description = "Reason for the cancellation and optional replacement calculation inputs"),
    responses(
        (status = 201, description = "The Stornorechnung and, when requested, its replacement invoice", body = serde_json::Value),
        (status = 400, description = "Invalid request or billing dates", body = crate::openapi::Problem),
        (status = 403, description = "Correction or replacement calculation is unauthorized", body = crate::openapi::Problem),
        (status = 404, description = "No such billing record in this tenant (`RECORD_NOT_FOUND`)", body = crate::openapi::Problem),
        (status = 409, description = "Invoice already cancelled, unissued, or replacement withheld", body = crate::openapi::Problem),
        (status = 422, description = "Missing reason, invalid replacement scope or unbillable inputs", body = crate::openapi::Problem),
        (status = 502, description = "Billing input service unavailable", body = crate::openapi::Problem),
    )
)]
pub async fn post_correction(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(id): Path<Uuid>,
    Json(req): Json<CorrectionRequest>,
) -> BillingResult<impl IntoResponse> {
    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "correct-billing", &cfg.tenant)?;
    let original = fetch_billing_record(&pool, &cfg.tenant, id)
        .await?
        .ok_or_else(|| BillingError::not_found("RECORD_NOT_FOUND", "billing record not found"))?;

    if original.outcome == "cancelled" {
        check_cancelled(&pool, &cfg.tenant, original.id).await?;
    }
    ensure_correctable(original.is_correction, &original.outcome)?;
    if req.reason.trim().is_empty() {
        return Err(BillingError::unprocessable(
            "CORRECTION_REASON_REQUIRED",
            "a correction needs a reason",
        ));
    }
    if req.replacement.is_some() {
        authorize(&cedar, &claims, "run-billing", &cfg.tenant)?;
    }
    let new_nr = next_rechnungsnummer(
        &pool,
        &cfg.tenant,
        series::CORRECTION,
        req.rechnungsnummer.as_deref(),
        original.period_from,
    )
    .await?;
    let cancellation = Cancellation {
        original,
        number: new_nr,
        reason: req.reason,
    };
    if let Some(replacement) = req.replacement {
        let original = &cancellation.original;
        let dates = parse_period(&replacement.period_from, &replacement.period_to)?;
        if replacement.lf_mp_id != original.lf_mp_id
            || dates != (original.period_from, original.period_to)
            || original.dokumentart != "RECHNUNG"
        {
            return Err(BillingError::unprocessable(
                "REPLACEMENT_SCOPE_MISMATCH",
                "the replacement must bill the same invoice issuer and period",
            ));
        }
        let malo_id = original.malo_id.clone();
        return super::calculate::calculate(pool, deps, malo_id, replacement, Some(cancellation))
            .await;
    }
    let mut tx = pool.begin().await?;
    let reversals = crate::rating::reverse_record(&cancellation.original, &cancellation.reason)?;
    let mut document = cancellation.issue(&mut tx, cfg, &reversals).await?;
    document["next"] = serde_json::json!(
        "the period is free again — POST /api/v1/billing/{malo_id}/calculate to re-bill it"
    );
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(document)))
}

pub(super) struct Cancellation {
    pub(super) original: crate::pg::BillingRecordRow,
    number: String,
    pub(super) reason: String,
}

impl Cancellation {
    pub(super) async fn issue(
        &self,
        tx: &mut sqlx::PgConnection,
        cfg: &BillingdConfig,
        rated_charges: &[serde_json::Value],
    ) -> BillingResult<serde_json::Value> {
        let original = &self.original;
        // Lock after rating so upstream calls never hold the invoice row.
        let outcome: String = sqlx::query_scalar(
            "SELECT outcome FROM billing_records WHERE tenant=$1 AND id=$2 FOR UPDATE",
        )
        .bind(&cfg.tenant)
        .bind(original.id)
        .fetch_one(&mut *tx)
        .await?;
        if outcome == "cancelled" {
            check_cancelled(&mut *tx, &cfg.tenant, original.id).await?;
        }
        let new_nr = &self.number;
        let original_nr = &original.rechnungsnummer;
        let corrected_json =
            negate_rechnung_json_for_correction(&original.rechnung_json, original_nr, new_nr);

        // Validate the stored field-by-field reversal before publishing any financial event.
        let corrected: rubo4e::current::Rechnung = serde_json::from_value(corrected_json.clone())
            .map_err(|e| {
            anyhow::anyhow!("the correction is not a readable BO4E Rechnung: {e}")
        })?;
        mako_markt::bo4e::ensure_conformant(&corrected)
            .map_err(|e| anyhow::anyhow!("the correction is not a valid BO4E document: {e}"))?;

        let netto = -original.total_netto_eur;
        let brutto = -original.total_brutto_eur;

        let correction_id = insert_correction_record(
            &mut *tx,
            &crate::pg::NewBillingRecord {
                rated_charges,
                tenant: &cfg.tenant,
                malo_id: &original.malo_id,
                vertrags_nr: original.vertrags_nr.as_deref(),
                lf_mp_id: &original.lf_mp_id,
                product_code: &original.product_code,
                category: &original.category,
                rechnungsnummer: new_nr,
                period_from: original.period_from,
                period_to: original.period_to,
                rechnung_json: &corrected_json,
                total_netto_eur: netto,
                total_brutto_eur: brutto,
                // The Storno's lines are the original's, negated in the insert.
                steuerzeilen: &[],
                due_on: None,
            },
            original.id,
            Some(&self.reason),
        )
        .await?;

        let ce = rechnung_erstellt_ce(
            &cfg.tenant,
            correction_id,
            &original.malo_id,
            &original.lf_mp_id,
            &corrected_json,
            true,
        )?;
        issue_record(&mut *tx, cfg, correction_id, &ce).await?;

        // The correction credits the original: reuse its EN 16931 model as a credit
        // note (positive amounts, document type 381) so the render endpoints serve a
        // conformant Stornorechnung without re-billing.
        if let Some(model) = &original.en16931_json {
            let model = serde_json::from_value(model.clone()).map_err(anyhow::Error::from)?;
            let credit = crate::einvoice::to_credit_note(&model, new_nr)?;
            crate::einvoice::store_model(&mut *tx, correction_id, &credit).await?;
        }
        Ok(serde_json::json!({
            "original_id": original.id,
            "original_rechnungsnummer": original_nr,
            "correction_id": correction_id,
            "rated_charges": crate::rating::delivery_lines(rated_charges),
            "malo_id": original.malo_id,
            "period_from": original.period_from.to_string(),
            "period_to": original.period_to.to_string(),
            "rechnungsnummer": new_nr,
            "credit_netto_eur": netto,
            "credit_brutto_eur": brutto,
            "reason": self.reason,
            "original_outcome": "cancelled",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::ensure_correctable;

    /// A withheld draft has been booked nowhere, so crediting it would post an
    /// unbalanced CREDIT against nothing.
    #[test]
    fn a_never_issued_draft_cannot_be_reversed() {
        let err = ensure_correctable(false, "generated")
            .expect_err("a withheld draft has not been booked and cannot be credited");
        assert_eq!(err.code(), "NOT_YET_ISSUED");
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);
        // The remedy is named, because the caller has two and they differ.
        let msg = err.to_string();
        assert!(
            msg.contains("calculate") && msg.contains("release"),
            "{msg}"
        );
    }

    /// Everything that has been issued may be reversed, whatever happened to it
    /// afterwards — a paid or disputed invoice is exactly what a Storno is for.
    #[test]
    fn an_issued_record_may_be_reversed_in_any_later_state() {
        for outcome in ["dispatched", "paid", "partial", "disputed"] {
            assert!(
                ensure_correctable(false, outcome).is_ok(),
                "{outcome} is an issued document",
            );
        }
    }

    /// A Storno of a Storno, and a second Storno of one original.
    #[test]
    fn a_correction_and_a_cancelled_record_are_still_refused() {
        assert_eq!(
            ensure_correctable(true, "dispatched")
                .expect_err("no Storno of a Storno")
                .code(),
            "CANNOT_CORRECT_A_CORRECTION",
        );
        assert_eq!(
            ensure_correctable(false, "cancelled")
                .expect_err("already reversed")
                .code(),
            "ALREADY_CANCELLED",
        );
    }
}
