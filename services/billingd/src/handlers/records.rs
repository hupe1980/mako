//! Billing record read endpoints (list / get / XRechnung download / PDF).

use super::*;

use en16931_formats::zugferd::Profile;

// ── Records ────────────────────────────────────────────────────────────────────

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChargeMatch {
    tenant: String,
    malo_id: String,
    contract: String,
    charges: Vec<ChargeProof>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChargeProof {
    charge: String,
    evidence: String,
    corrects: Option<String>,
    kind: Option<String>,
}

/// Check the entire set in one snapshot without disclosing invoice contents.
#[utoipa::path(
    post, path = "/api/v1/billing/charges/match", tag = "records",
    request_body = ChargeMatch,
    responses(
        (status = 200, description = "Every charge matches issued evidence at this supply point", body = bool),
        (status = 403, description = "Cedar read-billing refused", body = crate::openapi::Problem)
    )
)]
pub async fn match_charges(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Json(request): Json<ChargeMatch>,
) -> BillingResult<Json<bool>> {
    authorize(&cedar, &claims, "read-billing", &deps.cfg.tenant)?;
    if request.tenant != deps.cfg.tenant
        || request.charges.is_empty()
        || !request.contract.starts_with("mako:vertrag/")
    {
        return Ok(Json(false));
    }
    let mut pending = std::collections::BTreeMap::new();
    for proof in &request.charges {
        if pending.insert(proof.charge.as_str(), proof).is_some() {
            return Ok(Json(false));
        }
    }
    let references: Vec<_> = pending.keys().copied().collect();
    let lines: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT line FROM billing_charge_references c
         JOIN billing_records r ON r.id=c.record_id AND r.tenant=c.tenant
         CROSS JOIN LATERAL jsonb_array_elements(r.rated_charges) line
         WHERE c.tenant=$1 AND c.client_reference=ANY($2) AND r.malo_id=$3
           AND r.dispatched_at IS NOT NULL AND line->>'source_reference'=$4
           AND line->>'client_reference'=c.client_reference
           AND (line->>'corrects') IS NOT DISTINCT FROM c.corrects
           AND (c.corrects IS NULL OR EXISTS (
             SELECT 1 FROM billing_charge_references o
             JOIN billing_records b ON b.id=o.record_id AND b.tenant=o.tenant
             CROSS JOIN LATERAL jsonb_array_elements(b.rated_charges) original
             WHERE o.tenant=c.tenant AND o.client_reference=c.corrects AND b.malo_id=r.malo_id
               AND b.dispatched_at IS NOT NULL AND original->>'client_reference'=o.client_reference
               AND original->>'source_reference'=$4))",
    )
    .bind(&request.tenant)
    .bind(&references)
    .bind(&request.malo_id)
    .bind(&request.contract)
    .fetch_all(&pool)
    .await?;
    for line in lines {
        let Some(proof) = line["client_reference"]
            .as_str()
            .and_then(|key| pending.remove(key))
        else {
            return Ok(Json(false));
        };
        if line["rating_evidence_digest"] != proof.evidence
            || line["corrects"].as_str() != proof.corrects.as_deref()
            || proof.kind.as_deref() != crate::rating::correction_kind(&line)
            || !crate::rating::evidence_matches(&line)?
        {
            return Ok(Json(false));
        }
    }
    Ok(Json(pending.is_empty()))
}

#[utoipa::path(
    get,
    path = "/api/v1/billing",
    tag = "records",
    params(
        RecordsQuery,
    ),
    extensions(("x-mcp" = json!({"tool":"list_billing_records","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Billing records, newest first", body = serde_json::Value),
        (status = 403, description = "Cedar `read-billing` refused", body = crate::openapi::Problem),
    )
)]
pub async fn list_records(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Query(q): Query<RecordsQuery>,
) -> BillingResult<impl IntoResponse> {
    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "read-billing", &cfg.tenant)?;
    let rows = list_billing_records(
        &pool,
        &cfg.tenant,
        &crate::pg::RecordFilter {
            malo_id: q.malo_id.as_deref(),
            vertrags_nr: q.vertrags_nr.as_deref(),
            lf_mp_id: q.lf_mp_id.as_deref(),
            outcome: q.outcome.as_deref(),
            category: q.category.as_deref(),
            is_correction: q.is_correction,
            issued: q.issued,
            // Clamped at both ends: `min` alone let `?limit=-1` through to
            // `LIMIT -1`, which PostgreSQL rejects — a 500 for a request the
            // API should simply have bounded.
            limit: q.limit.unwrap_or(100).clamp(1, 1000),
        },
    )
    .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RecordsQuery {
    pub malo_id: Option<String>,
    /// vertragd's contract number: one customer's invoices at a Marktlokation.
    pub vertrags_nr: Option<String>,
    pub lf_mp_id: Option<String>,
    pub outcome: Option<String>,
    /// One category — `VPP`, `SAMMEL`, `STROM`, …
    pub category: Option<String>,
    /// `true` = only Storno/Korrektur rows, `false` = only originals.
    pub is_correction: Option<bool>,
    /// `true` = only invoices issued to the customer, `false` = only withheld ones.
    pub issued: Option<bool>,
    pub limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/v1/billing/{id}",
    tag = "records",
    params(
        ("id" = uuid::Uuid, Path, description = "The billing record"),
    ),
    extensions(("x-mcp" = json!({"tool":"get_billing_record","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The record with its BO4E Rechnung", body = serde_json::Value),
        (status = 403, description = "Cedar `read-billing` refused", body = crate::openapi::Problem),
        (status = 404, description = "No such billing record in this tenant (`RECORD_NOT_FOUND`)", body = crate::openapi::Problem),
    )
)]
pub async fn get_record(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(id): Path<Uuid>,
) -> BillingResult<impl IntoResponse> {
    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "read-billing", &cfg.tenant)?;
    let row = fetch_billing_record(&pool, &cfg.tenant, id)
        .await?
        .ok_or_else(|| BillingError::not_found("RECORD_NOT_FOUND", "billing record not found"))?;
    Ok(Json(row))
}

/// The sealed interval evidence of an issued charge in the caller's tenant.
#[utoipa::path(
    get, path = "/api/v1/billing/charges/{reference}/evidence", tag = "records",
    params(("reference" = String, Path, description = "Issued charge client_reference")),
    responses(
        (status = 200, description = "Rating evidence with the credited interval quantities", body = serde_json::Value),
        (status = 403, description = "Cedar read-billing refused", body = crate::openapi::Problem),
        (status = 404, description = "No issued interval evidence for this charge", body = crate::openapi::Problem),
        (status = 409, description = "The stored evidence digest does not match the charge", body = crate::openapi::Problem)
    )
)]
pub async fn get_charge_evidence(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(reference): Path<String>,
) -> BillingResult<impl IntoResponse> {
    authorize(&cedar, &claims, "read-billing", &deps.cfg.tenant)?;
    let line: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT line FROM billing_charge_references c JOIN billing_records r
         ON r.id=c.record_id AND r.tenant=c.tenant CROSS JOIN LATERAL jsonb_array_elements(r.rated_charges) line
         WHERE c.tenant=$1 AND c.client_reference=$2 AND line->>'client_reference'=$2
         AND line #> '{extensions,energy,quantity_trace}' IS NOT NULL AND r.dispatched_at IS NOT NULL",
    ).bind(&deps.cfg.tenant).bind(&reference).fetch_optional(&pool).await?;
    let line = line.ok_or_else(|| {
        BillingError::not_found(
            "CHARGE_EVIDENCE_MISSING",
            "No issued interval evidence for this charge.",
        )
    })?;
    Ok(Json(crate::rating::verified_evidence(&line)?))
}

/// Fetch a record and its stored EN 16931 model, or say precisely which is
/// missing.
///
/// Every render endpoint needs exactly this pair, so the two `else` branches
/// are written once. `MODEL_MISSING` is its own code because it is a different
/// problem from a missing record: the invoice exists, but nothing can be
/// rendered from it until the calculation is re-run.
pub async fn record_with_model(
    pool: &PgPool,
    cfg: &crate::config::BillingdConfig,
    id: Uuid,
) -> BillingResult<(crate::pg::BillingRecordRow, en16931::Invoice)> {
    record_with_model_am(pool, cfg, id, mako_fristen::heute()).await
}

/// [`record_with_model`] with the date a paper document would be übermittelt
/// — today in production, a fixed day in a test, so § 27 Abs. 38 UStG is
/// decided on the same date whatever day the test runs.
pub async fn record_with_model_am(
    pool: &PgPool,
    cfg: &crate::config::BillingdConfig,
    id: Uuid,
    uebermittelt: time::Date,
) -> BillingResult<(crate::pg::BillingRecordRow, en16931::Invoice)> {
    let row = fetch_billing_record(pool, &cfg.tenant, id)
        .await?
        .ok_or_else(|| BillingError::not_found("RECORD_NOT_FOUND", "billing record not found"))?;
    let model = row
        .en16931_json
        .as_ref()
        .and_then(|v| serde_json::from_value::<en16931::Invoice>(v.clone()).ok())
        .ok_or_else(|| match row.en16931_blocked.as_deref() {
            // The invoice *cannot* have one, and the record says why. Telling
            // the operator to re-run would produce the same refusal.
            Some(reason) => papier_oder_verweigerung(&row, cfg, reason, uebermittelt),
            None => BillingError::unprocessable(
                "MODEL_MISSING",
                "record has no EN 16931 model — re-run the billing calculation",
            ),
        })?;
    Ok((row, model))
}

/// The answer for a record with no EN 16931 model: paper, where § 27 Abs. 38
/// UStG still admits it for this recipient and supply, or a refusal naming
/// why it does not.
///
/// `uebermittelt` is the day the paper document would go out; the supply is
/// dated by the record's last day.
fn papier_oder_verweigerung(
    row: &crate::pg::BillingRecordRow,
    cfg: &crate::config::BillingdConfig,
    reason: &str,
    uebermittelt: time::Date,
) -> BillingError {
    use mako_fristen::e_rechnung::{Form, SonstigeRechnungFall, sonstige_rechnung_zulaessig};
    let jahr = row.period_to.year() - 1;
    let gesamtumsatz = match cfg.e_rechnung.gesamtumsatz_im(
        crate::config::Steueridentitaet {
            ust_id: row.aussteller_ust_id.as_deref(),
            steuernummer: row.aussteller_steuernummer.as_deref(),
        },
        jahr,
    ) {
        Ok(eur) => eur,
        Err((a, b)) => {
            return BillingError::unprocessable(
                "PAPIER_UNZULAESSIG",
                format!(
                    "this document has no valid EN 16931 representation ({reason}), and paper \
                     is not admissible: [e_rechnung] gesamtumsatz {jahr} states {a} EUR under \
                     one of the issuer's tax identities and {b} EUR under the other"
                ),
            );
        }
    };
    let fall = SonstigeRechnungFall {
        ausgefuehrt: row.period_to,
        uebermittelt,
        form: Form::Papier,
        empfaenger_unternehmer: row.empfaenger_unternehmer,
        zustimmung: None,
        // Rounded up to the cent: a fraction above 800 000 EUR stays above it.
        // The record's own Rechnungsaussteller selects the figure; a record
        // with no recorded issuer, or an issuer with no entry, has none.
        gesamtumsatz_vorjahr_cent: gesamtumsatz
            .map(|eur| (eur * rust_decimal::Decimal::ONE_HUNDRED).ceil())
            .and_then(|c| rust_decimal::prelude::ToPrimitive::to_i64(&c)),
    };
    match sonstige_rechnung_zulaessig(fall) {
        Ok(grund) => BillingError::unprocessable(
            "MODEL_NOT_REPRESENTABLE",
            format!(
                "this document has no valid EN 16931 representation and can only be issued \
                 on paper ({}): {reason}",
                grund.grundlage()
            ),
        ),
        Err(nicht) => BillingError::unprocessable(
            "PAPIER_UNZULAESSIG",
            format!(
                "this document has no valid EN 16931 representation ({reason}), and paper is \
                 not admissible: {nicht}"
            ),
        ),
    }
}

/// `GET /api/v1/billing/{id}/xrechnung` — ZUGFeRD 2.3 / XRechnung 3.0 CII XML.
#[utoipa::path(
    get,
    path = "/api/v1/billing/{id}/xrechnung",
    tag = "documents",
    params(
        ("id" = uuid::Uuid, Path, description = "The billing record"),
    ),
    extensions(("x-mcp" = json!({"tool":"get_xrechnung","level":"read","manual":true}))),
    responses(
        (status = 200, description = "EN 16931 CII XML rendered from the stored model", content_type = "application/xml", body = String),
        (status = 403, description = "Cedar `read-billing` refused", body = crate::openapi::Problem),
        (status = 404, description = "No such billing record in this tenant (`RECORD_NOT_FOUND`)", body = crate::openapi::Problem),
        (status = 422, description = "No stored EN 16931 model, or one that does not satisfy its profile", body = crate::openapi::Problem),
    )
)]
pub async fn get_xrechnung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(id): Path<Uuid>,
) -> BillingResult<impl IntoResponse> {
    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "read-billing", &cfg.tenant)?;
    // Render from the stored EN 16931 semantic model (per-line VAT intact) via
    // `en16931-formats`.
    let (_, model) = record_with_model(&pool, cfg, id).await?;
    Ok(xml_download(
        crate::einvoice::render_cii(&model).map_err(not_writable)?,
        format!("xrechnung-{id}.xml"),
    ))
}

/// A stored model the target syntax's schema has no form for: refused, naming
/// the missing terms, instead of written as a file every receiver rejects.
pub(crate) fn not_writable(e: en16931_formats::Unwritable) -> BillingError {
    BillingError::unprocessable(
        "MODEL_NOT_WRITABLE",
        format!("{e} — re-run the billing calculation"),
    )
}

/// An XML document as an attachment download.
pub(crate) fn xml_download(xml: String, filename: String) -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/xml; charset=UTF-8".to_owned(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        xml,
    )
}

/// The invoice payload a render carries: the CII, the profile it declares, and
/// the date the document bears.
pub struct Payload {
    pub xml: String,
    pub specification_id: String,
    pub date: time::Date,
}

/// Prove a stored model against its own BT-24 and render the CII.
///
/// Pure — no renderer, no I/O. Both the on-demand PDF and the issued document
/// go through it: `outputd` wraps an invalid payload exactly as faithfully as a
/// valid one, so the sender is the only place this check can live.
///
/// # Errors
///
/// A BT-24 that does not declare an EN 16931 invoice, a model that does not
/// satisfy the profile it declares, or a missing BT-24 — each naming the fix.
pub fn prepare_payload(
    row: &crate::pg::BillingRecordRow,
    model: &en16931::Invoice,
) -> BillingResult<Payload> {
    // The profile the document declares decides the embedded filename and the
    // carrier's conformance level; a B2G document is additionally *proven*
    // against XRechnung before it is sent to the renderer, so a rejectable file
    // cannot ship. What the invoice *says* is proven here, where the model
    // lives; how it *looks* is outputd's job.
    let profile = model
        .specification_id
        .as_deref()
        .map_or(Profile::Unknown, Profile::parse);
    // A profile that is not an EN 16931 invoice (MINIMUM, BASIC WL) — or one
    // this system does not recognise — cannot be wrapped in a carrier that
    // claims to hold an invoice. outputd would refuse it too, but from here
    // that surfaces as a gateway error; the defect is in this record's BT-24,
    // and the answer must say so.
    if let en16931_formats::zugferd::IsInvoice::No(why) = profile.is_en16931_invoice() {
        return Err(BillingError::unprocessable(
            "BT24_NOT_AN_INVOICE",
            format!(
                "the stored model's BT-24 declares {profile}, which is not an EN 16931 \
                 invoice ({why}) — re-run the billing calculation"
            ),
        ));
    }
    let xml = match profile {
        Profile::XRechnung => crate::einvoice::render_xrechnung_cii(model).map_err(|findings| {
            BillingError::unprocessable_with(
                "XRECHNUNG_NOT_CONFORMANT",
                "this document declares XRechnung but does not satisfy it",
                serde_json::json!({ "violated_rules": findings }),
            )
        })?,
        // Everything else is plain CII — validated before it leaves billingd.
        // outputd wraps whatever payload it is handed exactly as faithfully
        // when it is invalid, so the sender is the only place this check can
        // live.
        _ => {
            let fatal: Vec<String> = crate::einvoice::validate(model)
                .fatal()
                .map(|f| format!("[{}] {} — {}", f.rule, f.path, f.message))
                .collect();
            if !fatal.is_empty() {
                return Err(BillingError::unprocessable_with(
                    "PROFILE_NOT_SATISFIED",
                    "the stored model does not satisfy the profile it declares in BT-24 — \
                     re-run the billing calculation",
                    serde_json::json!({ "violated_rules": fatal }),
                ));
            }
            crate::einvoice::render_cii(model).map_err(not_writable)?
        }
    };
    let specification_id = model.specification_id.clone().ok_or_else(|| {
        BillingError::unprocessable(
            "BT24_MISSING",
            "the stored model carries no BT-24 — re-run the billing calculation",
        )
    })?;

    // BT-2, not the wall clock: `datetime.today()` in the template and the
    // PDF's creation timestamp are both the invoice's own date. Falling back to
    // the period end keeps a model without BT-2 deterministic rather than
    // letting the clock in through the back door.
    let date: time::Date = model.issue_date.map_or(row.period_to, Into::into);

    Ok(Payload {
        xml,
        specification_id,
        date,
    })
}

/// A finished render and whether the record's appearance is now fixed.
pub struct Rendered {
    pub rendered: crate::clients::RenderedDocument,
    /// `true` once the record pins a template — the point after which the bytes
    /// are reproducible and the response is cacheable.
    pub is_pinned: bool,
}

/// Prove a stored record's model against its BT-24, render the CII, and have
/// `outputd` produce the ZUGFeRD carrier.
///
/// Shared by `GET /{id}/pdf` and the issue path, so a customer cannot download
/// an invoice whose delivered copy was proven differently.
///
/// # Errors
///
/// Every refusal `GET /{id}/pdf` can answer with: a BT-24 that is not an
/// invoice, a model that does not satisfy the profile it declares, a renderer
/// that will not agree on a template.
pub async fn render_record(
    pool: &PgPool,
    deps: &Arc<BillingDeps>,
    id: Uuid,
    row: &crate::pg::BillingRecordRow,
    model: &en16931::Invoice,
) -> BillingResult<Rendered> {
    let outputd = &deps.outputd;
    let Payload {
        xml,
        specification_id,
        date,
    } = prepare_payload(row, model)?;
    // First render with the pinned template if the record has one, otherwise
    // with whatever outputd has rolled out for the tenant. outputd names the
    // template it used in `X-Mako-Template-Hash`; for an issued record that
    // hash is then pinned so a request a decade later reproduces the document
    // that was sent rather than re-styling it. A draft pins nothing and renders
    // with the current layout every time — see [`crate::pg::pin_template`].
    //
    // Racing first renders of the same record are safe: the pin is a
    // conditional update that returns the winning hash, and the loser re-renders
    // once with the winner. Two renders suffice whenever outputd honours its
    // contract (a requested hash is the hash used); the bound turns a renderer
    // that does not into a 502 instead of a hot loop.
    let mut chosen = row.template_hash.clone();
    // Whether the record's appearance is now fixed. Only then is the response
    // cacheable — a draft renders with whatever template is current.
    let mut is_pinned = row.template_hash.is_some();
    let mut renders = 0;
    let rendered = loop {
        if renders >= 2 {
            return Err(BillingError::upstream(
                "outputd",
                "keeps answering with a template other than the requested one",
            ));
        }
        renders += 1;
        let ident = id.to_string();
        let link = crate::nachrechnen::public_link(&deps.cfg, id);
        let rendered = outputd
            .render_invoice(&crate::clients::RenderInvoiceRequest {
                model,
                xml: &xml,
                specification_id: &specification_id,
                template_hash: chosen.as_deref(),
                date,
                ident: &ident,
                nachrechnen_url: link.as_deref(),
            })
            .await
            .map_err(|e| match e {
                // outputd's deterministic refusals are this record's (or this
                // tenant's rollout state's) fault — relay them as such. Only a
                // renderer that cannot answer is a gateway problem.
                e @ crate::clients::OutputdError::Refused { .. } => {
                    BillingError::unprocessable("RENDER_REFUSED", e.to_string())
                }
                e => BillingError::upstream("outputd", format!("{e:#}")),
            })?;
        if chosen.as_deref() == Some(rendered.template_hash.as_str()) {
            break rendered; // pinned render — nothing left to agree on
        }
        match crate::pg::pin_template(pool, id, &rendered.template_hash).await? {
            // Draft (no pin written): ship it, and do not claim it is immutable.
            None => {
                is_pinned = false;
                break rendered;
            }
            // This render won the pin: from now on the document is fixed.
            Some(pinned) if pinned == rendered.template_hash => {
                is_pinned = true;
                break rendered;
            }
            // A concurrent render pinned a different hash first — reproduce
            // *that* document.
            Some(pinned) => chosen = Some(pinned),
        }
    };

    Ok(Rendered {
        rendered,
        is_pinned,
    })
}

/// `GET /api/v1/billing/{id}/pdf` — the ZUGFeRD document.
///
/// One file that is both things a customer and their accounting software need:
/// a page a person reads, and the EN 16931 invoice embedded inside it. Both come
/// from the same stored model, so they cannot disagree.
///
/// The template is **pinned on the first render after dispatch**, so requesting
/// this a decade later reproduces the document that was issued rather than
/// re-styling it with whatever layout is current. A draft still renders with
/// the current template every time — see [`crate::pg::pin_template`].
///
/// # Conditional GET
///
/// A **pinned** record's PDF is immutable by construction: same stored model,
/// same pinned template, and a creation timestamp taken from BT-2 rather than
/// the clock, so the bytes are identical on every render. That is exactly what
/// a strong `ETag` and `Cache-Control: immutable` describe, and an
/// `If-None-Match` hit answers `304` without waking the renderer at all — a
/// customer portal was otherwise spending outputd's full render budget every
/// time somebody re-opened an invoice they had already seen.
///
/// A **draft** carries neither header: it re-renders with whatever template is
/// current, so it is not the same document twice and must not be cached.
#[utoipa::path(
    get,
    path = "/api/v1/billing/{id}/pdf",
    tag = "documents",
    params(
        ("id" = uuid::Uuid, Path, description = "The billing record"),
    ),
    responses(
        (status = 200, description = "ZUGFeRD PDF/A-3 with the CII XML embedded", content_type = "application/pdf", body = Vec<u8>),
        (status = 304, description = "A pinned record's PDF is unchanged (`If-None-Match`)"),
        (status = 403, description = "Cedar `read-billing` refused", body = crate::openapi::Problem),
        (status = 404, description = "No such billing record in this tenant (`RECORD_NOT_FOUND`)", body = crate::openapi::Problem),
        (status = 422, description = "The record cannot be rendered", body = crate::openapi::Problem),
        (status = 502, description = "An upstream service the calculation reads did not answer", body = crate::openapi::Problem),
    )
)]
pub async fn get_invoice_pdf(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
) -> BillingResult<axum::response::Response> {
    let cfg = &deps.cfg;
    authorize(&cedar, &claims, "read-billing", &cfg.tenant)?;
    // A Gebührenbescheid is no invoice: it carries no EN 16931 model and is
    // rendered by outputd's GEBUEHRENBESCHEID kind from its stored view.
    if let Some(row) = fetch_billing_record(&pool, &cfg.tenant, id).await?
        && row.dokumentart == crate::gebuehrenbescheid::GEBUEHRENBESCHEID
    {
        return render_bescheid(&pool, &deps, id, &row).await;
    }
    let (row, model) = record_with_model(&pool, cfg, id).await?;

    // The identity of the bytes: this record, rendered by this template. Only a
    // pinned record has one — a draft's appearance can still change.
    let etag = row
        .template_hash
        .as_deref()
        .map(|hash| format!("\"{id}-{hash}\""));
    if let Some(ref tag) = etag
        && headers
            .get(axum::http::header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').any(|c| c.trim() == tag))
    {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }

    let Rendered {
        rendered,
        is_pinned,
    } = render_record(&pool, &deps, id, &row, &model).await?;
    let name = model.number.as_deref().map_or_else(
        || id.to_string(),
        |n| {
            // BT-1 reaches an HTTP header here; a quote or a newline in it
            // would end the header early. ASCII-only, because `HeaderValue`
            // refuses non-ASCII outright — `is_alphanumeric` would wave an
            // umlaut through and turn it into a 500 at header construction.
            n.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        },
    );
    let mut response_headers = axum::http::HeaderMap::new();
    response_headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/pdf"),
    );
    if let Ok(v) =
        axum::http::HeaderValue::from_str(&format!("attachment; filename=\"rechnung-{name}.pdf\""))
    {
        response_headers.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    // The document that was actually rendered decides the validator, not the one
    // the record carried when the request arrived: this render may be the one
    // that pinned it. `private`, because an invoice is one customer's document
    // and must never land in a shared cache.
    if is_pinned
        && let Ok(v) =
            axum::http::HeaderValue::from_str(&format!("\"{id}-{}\"", rendered.template_hash))
    {
        response_headers.insert(axum::http::header::ETAG, v);
        response_headers.insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
    }
    Ok((StatusCode::OK, response_headers, rendered.pdf).into_response())
}

/// Render a Gebührenbescheid record with outputd's `GEBUEHRENBESCHEID` kind,
/// pinning the template on the first render after dispatch as an invoice is
/// ([`crate::pg::pin_template`]).
async fn render_bescheid(
    pool: &PgPool,
    deps: &Arc<BillingDeps>,
    id: Uuid,
    row: &crate::pg::BillingRecordRow,
) -> BillingResult<axum::response::Response> {
    let view = row.bescheid_json.as_ref().ok_or_else(|| {
        BillingError::unprocessable(
            "BESCHEID_VIEW_MISSING",
            "the Gebührenbescheid record carries no view — re-run the billing calculation",
        )
    })?;
    let date = view
        .get("datum")
        .and_then(serde_json::Value::as_str)
        .and_then(|d| {
            time::Date::parse(d, &time::format_description::well_known::Iso8601::DATE).ok()
        })
        .unwrap_or(row.period_to);
    let render = |hash: Option<String>| async move {
        deps.outputd
            .render_view(
                "GEBUEHRENBESCHEID",
                view,
                hash.as_deref(),
                date,
                &id.to_string(),
            )
            .await
            .map_err(|e| match e {
                e @ crate::clients::OutputdError::Refused { .. } => {
                    BillingError::unprocessable("RENDER_REFUSED", e.to_string())
                }
                e => BillingError::upstream("outputd", format!("{e:#}")),
            })
    };
    let mut rendered = render(row.template_hash.clone()).await?;
    if row.template_hash.as_deref() != Some(rendered.template_hash.as_str())
        && let Some(pinned) = crate::pg::pin_template(pool, id, &rendered.template_hash).await?
        && pinned != rendered.template_hash
    {
        rendered = render(Some(pinned)).await?;
    }
    let mut response_headers = axum::http::HeaderMap::new();
    response_headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/pdf"),
    );
    let name: String = row
        .rechnungsnummer
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if let Ok(v) = axum::http::HeaderValue::from_str(&format!(
        "attachment; filename=\"gebuehrenbescheid-{name}.pdf\""
    )) {
        response_headers.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    Ok((StatusCode::OK, response_headers, rendered.pdf).into_response())
}

// ── Issuing the invoice to the customer ───────────────────────────────────────

/// `POST /api/v1/billing/{id}/versenden` — issue this invoice, or this
/// Gebührenbescheid, as a document and queue it for delivery.
///
/// `GET /{id}/pdf` renders on demand, which answers neither question a supplier
/// is actually asked:
///
/// * **reproduce what was issued** — § 14b Abs. 1 Satz 1 UStG and
///   § 147 Abs. 1 Nr. 4, Abs. 3 Satz 1 AO keep the Rechnungsdoppel for eight
///   years in the form in which it was issued, and a re-render follows today's
///   template;
/// * **did the customer receive it** — § 40c Abs. 2 EnWG puts the invoice in
///   the customer's hands within three or six weeks of the period end.
///
/// This stores the rendered bytes in `outputd` and queues them on the
/// recipient's channels, idempotent on the Rechnungsnummer. A **draft** the
/// risk gate is holding is refused: it has no booked receivable, so sending it
/// would demand money the ledger does not record as owed.
#[utoipa::path(
    post,
    path = "/api/v1/billing/{id}/versenden",
    tag = "documents",
    params(
        ("id" = uuid::Uuid, Path, description = "The billing record"),
    ),
    responses(
        (status = 202, description = "Recorded in outputd for 8 years and queued on the customer's channels", body = serde_json::Value),
        (status = 403, description = "Cedar `issue-billing` refused", body = crate::openapi::Problem),
        (status = 404, description = "No such billing record in this tenant (`RECORD_NOT_FOUND`)", body = crate::openapi::Problem),
        (status = 409, description = "A draft the risk gate holds", body = crate::openapi::Problem),
        (status = 422, description = "The record cannot be rendered", body = crate::openapi::Problem),
        (status = 502, description = "An upstream service the calculation reads did not answer", body = crate::openapi::Problem),
    )
)]
pub async fn post_invoice_versenden(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(deps): Extension<Arc<BillingDeps>>,
    Path(id): Path<Uuid>,
) -> BillingResult<impl axum::response::IntoResponse> {
    let cfg = &deps.cfg;
    // The act that puts a document in front of a customer, so it is gated like
    // issuing one — not like reading it.
    authorize(&cedar, &claims, "issue-billing", &cfg.tenant)?;
    let issued = deliver_record(&pool, &deps, id).await?;
    Ok((StatusCode::ACCEPTED, axum::Json(issued)))
}

/// Who a record goes to and on which channels — one answer for an invoice and
/// the Gebührenbescheid beside it, so both reach the customer the same way.
///
/// The stored document names the party it is *addressed* to, `vertragd` holds
/// where they can be reached. Not fatal if that fails — the portal channel
/// needs no address, and a document reaching the portal beats one reaching
/// nobody because an e-mail column was empty.
async fn zustellung(
    deps: &BillingDeps,
    row: &crate::pg::BillingRecordRow,
) -> BillingResult<(serde_json::Value, Vec<String>)> {
    let contact = deps
        .vertragd
        .get_supply_contract(
            &row.malo_id,
            &row.lf_mp_id,
            row.period_from,
            row.period_to,
            false,
        )
        .await?
        .and_then(|v| v.rechnungsempfaenger);
    let mut channels = vec!["PORTAL".to_owned()];
    if contact.as_ref().and_then(|c| c.email.as_ref()).is_some() {
        channels.push("EMAIL".to_owned());
    }
    // A postal address is all-or-nothing. Mapping the contact row field by
    // field produced `{"line1":null,…}` for a customer with no address on
    // file — which is `Some` to `outputd`, so the `POST` channel was queued
    // against an address that does not exist instead of being suppressed with
    // a reason. `None` is the honest answer and the one that says so.
    let address = contact.as_ref().and_then(|c| {
        Some(serde_json::json!({
            "line1":     c.line1.as_deref()?,
            "post_code": c.post_code.as_deref()?,
            "city":      c.city.as_deref()?,
            "country":   c.country.as_deref().unwrap_or("DE"),
        }))
    });
    let recipient = serde_json::json!({
        "name":  contact.as_ref().and_then(|c| c.name.clone()),
        "email": contact.as_ref().and_then(|c| c.email.clone()),
        "address": address,
    });
    Ok((recipient, channels))
}

/// Issue a Gebührenbescheid record through outputd's `GEBUEHRENBESCHEID`
/// kind, on the channels its invoice would take, and pin the template it used.
///
/// The Bescheid has to reach the Schuldner: its Rechtsbehelfsfrist runs from
/// its Bekanntgabe, so one stored and never sent starts nothing.
///
/// # Errors
///
/// A record without its view, or an unreachable `outputd`.
pub async fn issue_and_deliver_bescheid(
    pool: &PgPool,
    deps: &Arc<BillingDeps>,
    id: Uuid,
    row: &crate::pg::BillingRecordRow,
) -> BillingResult<crate::clients::IssuedDocument> {
    let view = row.bescheid_json.as_ref().ok_or_else(|| {
        BillingError::unprocessable(
            "BESCHEID_VIEW_MISSING",
            "the Gebührenbescheid record carries no view — re-run the billing calculation",
        )
    })?;
    let date = view
        .get("datum")
        .and_then(serde_json::Value::as_str)
        .and_then(|d| {
            time::Date::parse(d, &time::format_description::well_known::Iso8601::DATE).ok()
        })
        .unwrap_or(row.period_to);
    let (recipient, channels) = zustellung(deps, row).await?;
    let issued = deps
        .outputd
        .issue_view(&crate::clients::IssueViewRequest {
            kind: crate::gebuehrenbescheid::GEBUEHRENBESCHEID,
            view,
            template_hash: row.template_hash.as_deref(),
            date,
            ident: id.to_string(),
            subject_ref: &row.rechnungsnummer,
            malo_id: &row.malo_id,
            recipient,
            channels,
        })
        .await
        .map_err(|e| BillingError::upstream("outputd", format!("{e:#}")))?;
    if row.template_hash.is_none() {
        crate::pg::pin_template(pool, id, &issued.template_hash).await?;
    }
    tracing::info!(
        record_id = %id, malo_id = %row.malo_id, bescheidnummer = %row.rechnungsnummer,
        document_id = %issued.document_id,
        "billingd: Gebührenbescheid issued to the Schuldner and queued for delivery"
    );
    Ok(issued)
}

/// Issue a record to its customer, whichever document it is: an invoice with
/// its ZUGFeRD carrier, a Gebührenbescheid through its own kind. What
/// `POST /{id}/versenden` and the § 40b runs send.
///
/// # Errors
///
/// An unknown record, a draft, a document that cannot be rendered, or an
/// unreachable `outputd`.
pub async fn deliver_record(
    pool: &PgPool,
    deps: &Arc<BillingDeps>,
    id: Uuid,
) -> BillingResult<crate::clients::IssuedDocument> {
    let cfg = &deps.cfg;
    let row = fetch_billing_record(pool, &cfg.tenant, id)
        .await?
        .ok_or_else(|| BillingError::not_found("RECORD_NOT_FOUND", "billing record not found"))?;
    if row.outcome != "dispatched" {
        return Err(BillingError::conflict(
            "NOT_YET_ISSUED",
            format!(
                "record {id} is a draft ({}), so it has no booked receivable — release it \
                 before sending it to the customer",
                row.outcome
            ),
        ));
    }
    if row.dokumentart == crate::gebuehrenbescheid::GEBUEHRENBESCHEID {
        return issue_and_deliver_bescheid(pool, deps, id, &row).await;
    }
    let (row, model) = record_with_model(pool, cfg, id).await?;
    if let Some(previous) = row.replaces_record_id {
        let cancellation: Uuid = sqlx::query_scalar(
            "SELECT id FROM billing_records WHERE tenant=$1 AND original_record_id=$2 AND is_correction",
        )
        .bind(&cfg.tenant)
        .bind(previous)
        .fetch_one(pool)
        .await?;
        let (storno, credit) = record_with_model(pool, cfg, cancellation).await?;
        // Both issue requests use immutable document numbers, including after a partial delivery.
        issue_and_deliver(pool, deps, cancellation, &storno, &credit).await?;
    }
    issue_and_deliver(pool, deps, id, &row, &model).await
}

/// Render a record, hand it to `outputd` as an issued document, and pin the
/// template it used. Shared by the endpoint above and the § 40b sweep.
///
/// # Errors
///
/// Every refusal `render_record` can answer with, plus an unreachable
/// `outputd`.
pub async fn issue_and_deliver(
    pool: &PgPool,
    deps: &Arc<BillingDeps>,
    id: Uuid,
    row: &crate::pg::BillingRecordRow,
    model: &en16931::Invoice,
) -> BillingResult<crate::clients::IssuedDocument> {
    // Prepare, do not render: outputd's document endpoint renders inside the
    // call that records the bytes, so rendering here would produce a second PDF
    // that is discarded — and a different one if the template moved between.
    let Payload {
        xml,
        specification_id,
        date,
    } = prepare_payload(row, model)?;
    let rechnungsnummer = model.number.clone().unwrap_or_else(|| id.to_string());

    let (recipient, channels) = zustellung(deps, row).await?;

    let issued = deps
        .outputd
        .issue_invoice(&crate::clients::IssueInvoiceRequest {
            model,
            xml,
            specification_id: &specification_id,
            template_hash: row.template_hash.as_deref(),
            date,
            ident: id.to_string(),
            rechnungsnummer: &rechnungsnummer,
            malo_id: &row.malo_id,
            kunden_nr: None,
            recipient,
            channels,
            nachrechnen_url: crate::nachrechnen::public_link(&deps.cfg, id),
        })
        .await
        .map_err(|e| BillingError::upstream("outputd", format!("{e:#}")))?;

    // Pin the layout the *sent* document used — the one the customer holds,
    // which is what § 147 AO reproducibility rests on.
    if row.template_hash.is_none() {
        crate::pg::pin_template(pool, id, &issued.template_hash).await?;
    }
    tracing::info!(
        record_id = %id, malo_id = %row.malo_id, %rechnungsnummer,
        document_id = %issued.document_id,
        "billingd: invoice issued to the customer and queued for delivery"
    );
    Ok(issued)
}
