//! Virtual meter endpoints — derived time series from a stored
//! [`VirtualMeterRule`](crate::domain::virtual_meter::VirtualMeterRule).

use super::*;

use crate::domain::virtual_meter::VirtualMeterRule;

// ── Virtual meter endpoints ──────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VirtualReadKind {
    Formula,
    CommunityShare,
}

/// Project the billable energy for one Messlokation and direction.
#[must_use = "the requested source register must be available"]
pub(super) async fn melo_energy(
    state: &HandlerState,
    malo_id: &metering::MaloId,
    melo_id: &metering::MeloId,
    direction: metering::Direction,
    window: (OffsetDateTime, OffsetDateTime),
    kind: VirtualReadKind,
) -> ApiResult<(Option<metering::Sparte>, Vec<metering::MeterInterval>)> {
    let (from, to) = window;
    let reads = state
        .repo
        .query(&TimeSeriesQuery {
            malo_id: malo_id.as_str().to_owned(),
            from,
            to,
            sparte: (kind == VirtualReadKind::CommunityShare).then_some(metering::Sparte::Strom),
            tenant: state.tenant.clone(),
        })
        .await
        .map_err(|e| {
            ApiError::internal(anyhow::anyhow!(
                "virtual meter source series {malo_id} could not be read: {e}"
            ))
        })?;
    // A formula can use its supplying MaLo. A community must distinguish all
    // named MeLos behind that MaLo to keep a shared reading from counting twice.
    let reads: Vec<MeterRead> = reads
        .into_iter()
        .filter(|r| match r.melo_id.as_deref() {
            Some(melo) => melo == melo_id.as_str(),
            None => kind == VirtualReadKind::Formula,
        })
        .collect();
    // A named sharing MeLo still needs evidence of the electricity flow direction.
    let intervals = reads.iter().filter_map(|r| r.interval().ok()).filter(|iv| {
        kind == VirtualReadKind::Formula || iv.obis().is_some_and(|code| code.is_electricity())
    });
    let projected = crate::domain::energy_intervals_from(
        intervals,
        match direction {
            metering::Direction::Export => crate::domain::EnergyDirection::Einspeisung,
            _ => crate::domain::EnergyDirection::Bezug,
        },
    );
    Ok((reads.first().map(|read| read.sparte), projected))
}

/// Load a stored rule.
async fn load_rule(
    state: &HandlerState,
    virtual_malo_id: &str,
) -> Result<VirtualMeterRule, axum::response::Response> {
    let row = sqlx::query(
        "SELECT rule_json FROM virtual_meter_configs WHERE virtual_malo_id = $1 AND tenant = $2 LIMIT 1",
    )
    .bind(virtual_malo_id)
    .bind(&state.tenant)
    .fetch_optional(state.repo.pool())
    .await
    .map_err(|e| {
        ApiError::internal(anyhow::Error::from(e).context(format!("virtual meter config query failed (virtual_malo_id {virtual_malo_id})"))).into_response()
    })?
    .ok_or_else(|| {
        ApiError::NotFound.into_response()
    })?;
    let rule_json: serde_json::Value = sqlx::Row::try_get(&row, "rule_json").map_err(|e| {
        ApiError::internal(
            anyhow::Error::from(e).context("failed to decode virtual meter rule_json"),
        )
        .into_response()
    })?;
    // A stored rule that no longer deserialises is a row edmd did not write.
    VirtualMeterRule::from_json(&rule_json).map_err(|e| {
        ApiError::internal(anyhow::anyhow!(
            "stored rule_json of {virtual_malo_id} does not deserialise: {e}"
        ))
        .into_response()
    })
}

/// `GET /api/v1/virtual/{virtual_malo_id}/lastgang`
///
/// Computes the virtual meter time series from the stored rule: a
/// Berechnungsformel is evaluated over its Messlokationen, a community share is
/// the tenant's grid draw after the community allocation. The result is NOT
/// stored in `meter_reads` — it is computed on demand.
///
/// Use `?from=` / `?to=` (RFC3339 UTC) to bound the query window.
#[utoipa::path(
    get,
    path = "/api/v1/virtual/{virtual_malo_id}/lastgang",
    tag = "virtual",
    params(("virtual_malo_id" = String, Path, description = "The virtual Marktlokation's id"), SimpleTimeParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_virtual_lastgang(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(virtual_malo_id): Path<String>,
    Query(params): Query<SimpleTimeParams>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let rule = match load_rule(&state, &virtual_malo_id).await {
        Ok(rule) => rule,
        Err(response) => return response,
    };
    let window = match rule {
        VirtualMeterRule::CommunityShare { .. } => {
            sharing_window(params.from.as_deref(), params.to.as_deref())
        }
        VirtualMeterRule::Formula { .. } => {
            read_window(params.from.as_deref(), params.to.as_deref())
                .map_err(|err| ApiError::bad_request(err.0))
        }
    };
    let (from, to) = match window {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };

    let unprocessable = |error: String| {
        ApiError::unprocessable_with(
            error,
            serde_json::json!({ "virtual_malo_id": virtual_malo_id }),
        )
        .into_response()
    };
    let series = match &rule {
        VirtualMeterRule::Formula { formula, sources } => {
            // Each input register read once, then evaluated in one pass.
            let mut inputs: BTreeMap<(metering::MeloId, metering::Direction), metering::Series> =
                BTreeMap::new();
            for (melo, flow) in formula.inputs() {
                let Some(malo) = sources.get(&melo) else {
                    return unprocessable(format!(
                        "the rule names no MaLo for Messlokation {melo}"
                    ));
                };
                let direction = flow.direction();
                let (sparte, intervals) = match melo_energy(
                    &state,
                    malo,
                    &melo,
                    direction,
                    (from, to),
                    VirtualReadKind::Formula,
                )
                .await
                {
                    Ok(reads) => reads,
                    Err(error) => return error.into_response(),
                };
                let Some(sparte) = sparte else {
                    return unprocessable(format!(
                        "Messlokation {melo} via MaLo {malo} has no series in the window"
                    ));
                };
                match crate::domain::vee::energy_series(sparte, &intervals) {
                    Ok(series) => {
                        inputs.insert((melo, direction), series);
                    }
                    Err(defect) => {
                        return unprocessable(format!(
                            "invalid series for Messlokation {melo}: {defect}"
                        ));
                    }
                }
            }
            match formula.eval(|melo, direction| inputs.get(&(*melo, direction))) {
                Ok(evaluation) => evaluation.series,
                Err(e) => return unprocessable(e.to_string()),
            }
        }
        VirtualMeterRule::CommunityShare { plant, tenant, .. } => {
            match community_allocation(&state, plant, Some(&virtual_malo_id), from, to).await {
                Ok(community) => {
                    let mut draw = Vec::with_capacity(community.allocation.rows().len());
                    for row in community.allocation.rows() {
                        let Some(share) = row.balance.members.get(tenant) else {
                            return unprocessable(format!(
                                "no share for the addressed participant {tenant}"
                            ));
                        };
                        match metering::MeterInterval::new(
                            row.from,
                            row.to,
                            share.supplementary_supply,
                            row.quality,
                        ) {
                            Ok(interval) => draw.push(interval),
                            Err(error) => return unprocessable(error.to_string()),
                        }
                    }
                    match metering::Series::new(
                        community.plant.resolution(),
                        community.plant.boundary(),
                        draw,
                    ) {
                        Ok(series) => series,
                        Err(e) => return unprocessable(e.to_string()),
                    }
                }
                Err(response) => return response,
            }
        }
    };

    let result: Vec<serde_json::Value> = series
        .iter()
        .map(|iv| {
            serde_json::json!({
                "from": crate::calendar::as_time(iv.from()), "to": crate::calendar::as_time(iv.to()),
                "value": iv.value(),
                "quality": crate::store::quality_to_str(iv.quality()),
            })
        })
        .collect();
    Json(serde_json::json!({
        "virtual_malo_id": virtual_malo_id,
        "rule_type": rule.kind(),
        "from": from, "to": to,
        "resolution": series.resolution().to_string(),
        "interval_count": result.len(),
        "intervals": result,
    }))
    .into_response()
}

/// `GET /api/v1/virtual/{virtual_malo_id}/berechnungsformel`
///
/// The virtual Marktlokation's Berechnungsformel in the UTILTS terms the NB
/// transmits it in (Prüfidentifikator 25001): its validity, its status, the
/// Rechenschritt yielding the Energiemenge and every Bestandteil. It is the
/// formula `/lastgang` computes with. A community share is no Berechnungsformel
/// and is refused with `keine_berechnungsformel`.
#[utoipa::path(
    get,
    path = "/api/v1/virtual/{virtual_malo_id}/berechnungsformel",
    tag = "virtual",
    params(("virtual_malo_id" = String, Path, description = "The virtual Marktlokation's id")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 404, description = "No virtual meter of that id", body = mako_service::ApiError),
        (status = 409, description = "`keine_berechnungsformel` — a community share", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_berechnungsformel(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(virtual_malo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "read-timeseries",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (rule_json, start, end): (serde_json::Value, time::Date, Option<time::Date>) = match sqlx::query_as(
        "SELECT rule_json, valid_from, valid_to FROM virtual_meter_configs WHERE virtual_malo_id=$1 AND tenant=$2",
    ).bind(&virtual_malo_id).bind(&state.tenant).fetch_optional(state.repo.pool()).await {
        Ok(Some(row)) => row,
        Ok(None) => return ApiError::NotFound.into_response(),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let rule = match VirtualMeterRule::from_json(&rule_json) {
        Ok(rule) => rule,
        Err(e) => {
            return ApiError::internal(anyhow::anyhow!("invalid stored formula: {e}"))
                .into_response();
        }
    };
    let VirtualMeterRule::Formula { formula, .. } = rule else {
        return ApiError::conflict(format!(
            "{virtual_malo_id} is a community share, not a Berechnungsformel"
        ))
        .with_code("keine_berechnungsformel")
        .into_response();
    };
    Json(formula_snapshot(&virtual_malo_id, &formula, start, end)).into_response()
}

/// The dated formula computed by edmd and transmitted to the assigned MSBs.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(super) struct FormulaRevision {
    virtual_malo_id: String,
    #[schemars(extend("format" = "date"))]
    gueltig_ab: String,
    #[schemars(extend("format" = "date"))]
    gueltig_bis: Option<String>,
    status: &'static str,
    ergebnis_schritt: u32,
    bestandteile: Vec<crate::domain::virtual_meter::Bestandteil>,
}
impl mako_service::EventPayload for FormulaRevision {
    const TYPE: &'static str = mako_events::messwert::FORMULA_CHANGED;
}

fn formula_snapshot(
    location: &str,
    formula: &metering::allocation::formula::Formula,
    start: time::Date,
    end: Option<time::Date>,
) -> FormulaRevision {
    let parts = crate::domain::virtual_meter::bestandteile(formula);
    FormulaRevision {
        virtual_malo_id: location.to_owned(),
        gueltig_ab: start.to_string(),
        gueltig_bis: end.map(|d| d.to_string()),
        status: crate::domain::virtual_meter::formelstatus(&parts),
        ergebnis_schritt: formula.result().get(),
        bestandteile: parts,
    }
}

/// `GET /api/v1/virtual` — list all virtual meter configurations for this tenant.
#[utoipa::path(
    get,
    path = "/api/v1/virtual",
    tag = "virtual",
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn list_virtual_meters(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "read-timeseries",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match sqlx::query("SELECT virtual_malo_id, display_name, rule_type, legal_basis, sparte, valid_from, valid_to, created_at FROM virtual_meter_configs WHERE tenant = $1 ORDER BY virtual_malo_id")
        .bind(&state.tenant)
        .fetch_all(state.repo.pool())
        .await {
        Ok(rows) => {
            let configs: Vec<serde_json::Value> = rows.iter().map(|r| {
                use sqlx::Row;
                serde_json::json!({
                    "virtual_malo_id": r.try_get::<String, _>("virtual_malo_id").unwrap_or_default(),
                    "display_name": r.try_get::<String, _>("display_name").unwrap_or_default(),
                    "rule_type": r.try_get::<String, _>("rule_type").unwrap_or_default(),
                    "legal_basis": r.try_get::<Option<String>, _>("legal_basis").unwrap_or_default(),
                    "sparte": r.try_get::<String, _>("sparte").unwrap_or_default(),
                    "valid_from": r.try_get::<time::Date, _>("valid_from").ok().map(|d| d.to_string()),
                    "valid_to": r.try_get::<Option<time::Date>, _>("valid_to").ok().flatten().map(|d| d.to_string()),
                    "created_at": r.try_get::<OffsetDateTime, _>("created_at").ok().map(|t| t.to_string()),
                })
            }).collect();
            Json(serde_json::json!({ "virtual_meters": configs, "count": configs.len() })).into_response()
        }
        Err(e) => {
            ApiError::internal(anyhow::Error::from(e).context("list_virtual_meters failed")).into_response()
        }
    }
}

/// The Sparte a virtual meter is filed under — the `CHECK` list on
/// `virtual_meter_configs.sparte`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VirtualMeterSparte {
    /// Electricity.
    #[default]
    Strom,
    /// Gas.
    Gas,
    /// Heat.
    Waerme,
    /// Water.
    Wasser,
}

impl VirtualMeterSparte {
    /// The column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strom => "STROM",
            Self::Gas => "GAS",
            Self::Waerme => "WAERME",
            Self::Wasser => "WASSER",
        }
    }
}

/// `POST /api/v1/virtual` body.
///
/// Read through `mako_service::Json`, so a key this struct does not declare is
/// a `422` naming it: a misspelt `legal_basis` would otherwise be stored as
/// absent and the community found under no regime. `rule_json` is the rule
/// itself — a [`VirtualMeterRule`], which denies unknown keys of its own.
#[derive(Debug, Deserialize)]
pub struct CreateVirtualMeterRequest {
    /// The virtual Marktlokation's own ID — the row's key. Required.
    pub virtual_malo_id: String,
    /// Label; the `virtual_malo_id` when absent.
    #[serde(default)]
    pub display_name: Option<String>,
    /// `STROM` when absent.
    #[serde(default)]
    pub sparte: VirtualMeterSparte,
    /// Statutory citation the community operates under, free text
    /// (e.g. `§42b EnWG`).
    #[serde(default)]
    pub legal_basis: Option<String>,
    /// First Berlin day covered by a sharing agreement. New agreements default to today.
    pub valid_from: Option<time::Date>,
    /// Last covered Berlin day. An open sharing agreement may be closed prospectively.
    pub valid_to: Option<time::Date>,
    /// The rule; its tag becomes `rule_type`.
    pub rule_json: VirtualMeterRule,
}

/// `POST /api/v1/virtual` — create a virtual meter configuration.
#[utoipa::path(
    post,
    path = "/api/v1/virtual",
    tag = "virtual",
    request_body(content = serde_json::Value, description = "A `CreateVirtualMeterRequest`"),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "The existing sharing rule has different terms", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn create_virtual_meter(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Json(body): Json<CreateVirtualMeterRequest>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "write-meter-reads",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    // `rule_type` is **derived** from the rule, never taken from the caller
    // beside it. Two fields describing the same thing drift: a body claiming one
    // kind while `rule_json` held another would be evaluated as one and found by
    // the community endpoint (which filters on `rule_type`) as the other.
    let rule = &body.rule_json;
    if let Some(melo) = rule.unsourced() {
        return ApiError::unprocessable(format!(
            "rule_json reads Messlokation {melo} but names no MaLo for it in `sources`"
        ))
        .into_response();
    }
    if matches!(rule, VirtualMeterRule::CommunityShare { .. }) && body.sparte.as_str() != "STROM" {
        return ApiError::unprocessable("a community share requires electricity").into_response();
    }
    if body
        .valid_from
        .zip(body.valid_to)
        .is_some_and(|(start, end)| end < start)
    {
        return ApiError::unprocessable("valid_to must be on or after valid_from").into_response();
    }
    let rule_type = rule.kind();
    let virtual_malo_id = body.virtual_malo_id.as_str();
    if virtual_malo_id.is_empty() {
        return ApiError::bad_request("virtual_malo_id is required").into_response();
    }
    if body.sparte.as_str() == "STROM"
        && matches!(rule, VirtualMeterRule::Formula { .. })
        && virtual_malo_id.parse::<metering::MaloId>().is_err()
    {
        return ApiError::unprocessable(
            "an electricity formula requires the market location's valid MaLo-ID",
        )
        .with_code("invalid_malo_id")
        .into_response();
    }
    let display_name = body.display_name.as_deref().unwrap_or(virtual_malo_id);
    let sparte = body.sparte.as_str();
    // The normalised document, so the stored JSON is the one edmd reads back.
    let rule_json = match serde_json::to_value(rule) {
        Ok(v) => v,
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e).context("could not serialise a VirtualMeterRule"),
            )
            .into_response();
        }
    };
    let legal_basis: Option<&str> = body.legal_basis.as_deref();

    let mut tx = match state.repo.pool().begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let lock = format!("virtual-meter:{}:{virtual_malo_id}", state.tenant);
    if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock)
        .execute(&mut *tx)
        .await
    {
        return ApiError::internal(e).into_response();
    }
    let previous: Option<(serde_json::Value, time::Date, Option<time::Date>, Option<String>)> = match sqlx::query_as(
        "SELECT rule_json, valid_from, valid_to, sparte FROM virtual_meter_configs WHERE virtual_malo_id = $1 AND tenant = $2"
    ).bind(virtual_malo_id).bind(&state.tenant).fetch_optional(&mut *tx).await {
        Ok(row) => row, Err(e) => return ApiError::internal(e).into_response(),
    };
    if previous.as_ref().is_some_and(|(old, _, end, commodity)| {
        old.get("FORMULA").is_some()
            && commodity.as_deref() == Some("STROM")
            && end.is_none_or(|date| date >= mako_fristen::heute())
            && (sparte != "STROM" || !matches!(rule, VirtualMeterRule::Formula { .. }))
    }) {
        return ApiError::conflict(
            "end the published electricity formula with valid_to before replacing it",
        )
        .with_code("formula_still_active")
        .into_response();
    }
    let stored: (time::Date, Option<time::Date>) = match sqlx::query_as(
        "WITH validity AS (
             SELECT COALESCE($8::date, (SELECT valid_from FROM virtual_meter_configs
                    WHERE virtual_malo_id = $1 AND tenant = $7), heute()) AS starts, $9::date AS ends
         )
         INSERT INTO virtual_meter_configs (virtual_malo_id, display_name, rule_type, rule_json, legal_basis, sparte, valid_from, valid_to, tenant)
         SELECT $1, $2, $3, $4, $5, $6, starts, ends, $7 FROM validity WHERE ends IS NULL OR ends >= starts
         ON CONFLICT (virtual_malo_id, tenant) DO UPDATE
            SET display_name = EXCLUDED.display_name,
                rule_type = EXCLUDED.rule_type,
                rule_json = EXCLUDED.rule_json,
                legal_basis = EXCLUDED.legal_basis,
                sparte = EXCLUDED.sparte,
                valid_from = CASE WHEN EXCLUDED.rule_type = 'FORMULA' THEN EXCLUDED.valid_from ELSE virtual_meter_configs.valid_from END,
                valid_to = COALESCE(EXCLUDED.valid_to, virtual_meter_configs.valid_to),
                updated_at = now()
         WHERE (virtual_meter_configs.rule_type <> 'COMMUNITY_SHARE' AND EXCLUDED.rule_type <> 'COMMUNITY_SHARE')
            OR (virtual_meter_configs.rule_json = EXCLUDED.rule_json
                AND virtual_meter_configs.sparte IS NOT DISTINCT FROM EXCLUDED.sparte
                AND virtual_meter_configs.legal_basis IS NOT DISTINCT FROM EXCLUDED.legal_basis
                AND ($8 IS NULL OR virtual_meter_configs.valid_from = $8)
                AND (EXCLUDED.valid_to IS NULL OR virtual_meter_configs.valid_to = EXCLUDED.valid_to
                     OR (virtual_meter_configs.valid_to IS NULL
                         AND EXCLUDED.valid_to >= GREATEST(heute(), virtual_meter_configs.valid_from))))
         RETURNING valid_from, valid_to"
    )
    .bind(virtual_malo_id).bind(display_name).bind(rule_type).bind(&rule_json).bind(legal_basis)
    .bind(sparte).bind(&state.tenant).bind(body.valid_from).bind(body.valid_to)
    .fetch_optional(&mut *tx).await {
        Ok(Some(row)) => row,
        Ok(None) => return ApiError::conflict("the rule or validity conflicts with the recorded configuration")
            .with_code("sharing_rule_conflict").with_fields(serde_json::json!({"virtual_malo_id":virtual_malo_id})).into_response(),
        Err(e) => return ApiError::internal(anyhow::Error::from(e).context("save virtual meter")).into_response(),
    };
    if let VirtualMeterRule::Formula { formula, .. } = rule
        && sparte == "STROM"
        && previous
            .as_ref()
            .is_none_or(|(old, start, end, commodity)| {
                old.pointer("/FORMULA/formula") != rule_json.pointer("/FORMULA/formula")
                    || (*start, *end) != stored
                    || commodity.as_deref() != Some(sparte)
            })
    {
        let event = match mako_service::CloudEvent::typed(
            mako_service::source("edmd", &state.tenant),
            virtual_malo_id,
            &formula_snapshot(virtual_malo_id, formula, stored.0, stored.1),
        ) {
            Ok(event) => event,
            Err(e) => return ApiError::internal(e).into_response(),
        };
        if let Err(e) = crate::outbox::emit_tx(&mut tx, &event).await {
            return ApiError::internal(e).into_response();
        }
    }
    match tx.commit().await {
        Ok(()) => (StatusCode::CREATED, Json(serde_json::json!({"virtual_malo_id":virtual_malo_id, "rule_type":rule_type, "status":"created"}))).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/virtual/{virtual_malo_id}` — get one virtual meter config.
#[utoipa::path(
    get,
    path = "/api/v1/virtual/{virtual_malo_id}",
    tag = "virtual",
    params(("virtual_malo_id" = String, Path, description = "The virtual Marktlokation's id")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_virtual_meter(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(virtual_malo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "read-timeseries",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT jsonb_build_object('virtual_malo_id', virtual_malo_id,
                    'display_name', COALESCE(display_name, ''), 'rule_type', rule_type,
                    'rule_json', rule_json, 'legal_basis', legal_basis, 'sparte', sparte,
                    'valid_from', valid_from, 'valid_to', valid_to)
         FROM virtual_meter_configs WHERE virtual_malo_id = $1 AND tenant = $2",
    )
    .bind(&virtual_malo_id)
    .bind(&state.tenant)
    .fetch_optional(state.repo.pool())
    .await
    {
        Ok(Some(config)) => Json(config).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(anyhow::Error::from(e).context("get_virtual_meter failed"))
            .into_response(),
    }
}

/// `DELETE /api/v1/virtual/{virtual_malo_id}` — remove a virtual meter configuration.
#[utoipa::path(
    delete,
    path = "/api/v1/virtual/{virtual_malo_id}",
    tag = "virtual",
    params(("virtual_malo_id" = String, Path, description = "The virtual Marktlokation's id")),
    responses(
        (status = 204, description = "Done, no body"),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 409, description = "Removing the rule would change its sharing roster", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn delete_virtual_meter(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(virtual_malo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "write-meter-reads",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let outcome: Result<(bool, Option<String>), _> = sqlx::query_as(
        "WITH removed AS (
            DELETE FROM virtual_meter_configs WHERE virtual_malo_id = $1 AND tenant = $2
                AND rule_type <> 'COMMUNITY_SHARE' AND (sparte IS DISTINCT FROM 'STROM' OR valid_to < heute()) RETURNING id
         )
         SELECT EXISTS(SELECT 1 FROM removed),
                (SELECT rule_type FROM virtual_meter_configs WHERE virtual_malo_id = $1 AND tenant = $2)",
    )
    .bind(&virtual_malo_id)
    .bind(&state.tenant)
    .fetch_one(state.repo.pool())
    .await;
    match outcome {
        Ok((true, _)) => StatusCode::NO_CONTENT.into_response(),
        Ok((false, Some(kind))) if kind == "FORMULA" => ApiError::conflict(
            "end the published electricity formula with valid_to before deleting it",
        )
        .with_code("formula_still_active")
        .into_response(),
        Ok((false, Some(_))) => ApiError::conflict(
            "deleting a sharing rule would change the recorded allocation roster",
        )
        .with_code("sharing_rule_conflict")
        .with_fields(serde_json::json!({"virtual_malo_id": virtual_malo_id}))
        .into_response(),
        Ok((false, None)) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(anyhow::Error::from(e).context("delete_virtual_meter failed"))
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{IngestionSource, Sparte};
    use time::macros::datetime;

    fn read(from: OffsetDateTime, value: &str, obis: &str, quality: QualityFlag) -> MeterRead {
        MeterRead {
            malo_id: "51238696012".to_owned(),
            melo_id: None,
            dtm_from: from,
            dtm_to: from + time::Duration::minutes(15),
            quantity_kwh: value.parse().expect("decimal"),
            quality,
            pid: 13025,
            sparte: Sparte::Strom,
            obis_code: Some(obis.to_owned()),
            tenant: "9910000000002".to_owned(),
            source: IngestionSource::Mscons,
            push_session: None,
            quality_warnings: None,
            sender_mp_id: None,
            allocation_version: "INITIAL".to_owned(),
            valid_from_tx: None,
            mscons_version: None,
            ablesung_herkunft: None,
        }
    }

    fn bezug(reads: &[MeterRead]) -> Vec<metering::MeterInterval> {
        crate::domain::energy_intervals(reads, crate::domain::EnergyDirection::Bezug)
    }

    /// A MeLo carrying both directions is the ordinary prosumer case. An
    /// operand names one register by its Energieflussrichtung, so the source
    /// is projected onto that direction — a tenant's "consumption" must never
    /// be its export series.
    #[test]
    fn a_bidirectional_melo_projects_onto_the_register_its_role_needs() {
        let slot = datetime!(2026-07-01 10:00 UTC);
        let reads = vec![
            read(slot, "5.0", "1-0:1.8.0", QualityFlag::Measured),
            read(slot, "3.0", "1-0:2.8.0", QualityFlag::Measured),
        ];

        let consumption = bezug(&reads);
        assert_eq!(consumption.len(), 1, "one slot, one value");
        assert_eq!(
            consumption[0].value().to_string(),
            "5.0",
            "a consumption source must read Bezug (1.8.x), never Einspeisung"
        );

        let generation =
            crate::domain::energy_intervals(&reads, crate::domain::EnergyDirection::Einspeisung);
        assert_eq!(generation.len(), 1);
        assert_eq!(
            generation[0].value().to_string(),
            "3.0",
            "a generation source must read Einspeisung (2.8.x), never Bezug"
        );
    }

    /// The total register (E = 0) beats its own HT/NT split, so a meter
    /// delivering both does not double-book or pick by sort order. Faulty,
    /// reactive and Fehlerregister rows never enter a derived series at all.
    #[test]
    fn same_direction_collisions_and_non_billable_rows_are_resolved() {
        let slot = datetime!(2026-07-01 10:00 UTC);
        let later = slot + time::Duration::minutes(15);
        let reads = vec![
            read(slot, "6.0", "1-0:1.8.1", QualityFlag::Measured),
            read(slot, "10.0", "1-0:1.8.0", QualityFlag::Measured),
            read(slot, "99.0", "1-0:3.8.0", QualityFlag::Measured),
            read(later, "7.0", "1-0:1.8.0", QualityFlag::Faulty),
        ];

        let out = bezug(&reads);
        assert_eq!(out.len(), 1, "the faulty slot must not contribute: {out:?}");
        assert_eq!(
            out[0].value().to_string(),
            "10.0",
            "the total register must win over its HT split, and Blindarbeit \
             must not be summed as Wirkarbeit"
        );
        let series = crate::domain::vee::energy_series(Sparte::Strom, &out).expect("one series");
        assert_eq!(series.len(), 1);
    }

    /// Reads `body` exactly as the route does: through `mako_service::Json`.
    async fn extract(body: &serde_json::Value) -> Result<CreateVirtualMeterRequest, ApiError> {
        use axum::extract::FromRequest as _;
        let request = axum::http::Request::post("/api/v1/virtual")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("request");
        Json::<CreateVirtualMeterRequest>::from_request(request, &())
            .await
            .map(|Json(body)| body)
    }

    /// The documented `FORMULA` example — numbered Rechenschritte as map keys —
    /// reads through the unknown-key refusal intact.
    fn formula_body() -> serde_json::Value {
        serde_json::json!({
            "virtual_malo_id": "10001234558",
            "rule_json": { "FORMULA": {
                "formula": { "result": 3, "steps": {
                    "1": { "PRODUCT": [ { "MELO": { "melo": "DE0001234567890000000000000000001",
                                                    "direction": "Z72", "loss_trafo": null,
                                                    "loss_line": null, "split": "0.5" } } ] },
                    "2": { "SUM": [ [ "Z70", { "STEP": 1 } ],
                                    [ "Z69", { "MELO": { "melo": "DE0001234567890000000000000000002",
                                                         "direction": "Z71", "loss_trafo": null,
                                                         "loss_line": null, "split": null } } ] ] },
                    "3": { "POSITIVE": 2 } } },
                "sources": { "DE0001234567890000000000000000001": "51238696012",
                             "DE0001234567890000000000000000002": "51238696012" } } }
        })
    }

    #[tokio::test]
    async fn a_formula_request_is_read_with_its_defaults() {
        let req = extract(&formula_body()).await.expect("a valid request");
        assert_eq!(req.rule_json.kind(), "FORMULA");
        assert_eq!(req.sparte, VirtualMeterSparte::Strom);
        assert_eq!(req.display_name, None);
        assert_eq!(req.rule_json.unsourced(), None);
    }

    /// A key the request does not declare is refused, not read as absent —
    /// which is what an untyped `serde_json::Value` body did.
    #[tokio::test]
    async fn an_unknown_top_level_key_is_refused() {
        let mut body = formula_body();
        body["legal_bases"] = serde_json::json!("§42b EnWG");
        let err = extract(&body).await.expect_err("an undeclared key");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    /// `rule_json` and `virtual_malo_id` are mandatory: absent, the request is
    /// refused rather than stored with a default.
    #[tokio::test]
    async fn a_missing_rule_or_id_is_refused() {
        for key in ["rule_json", "virtual_malo_id"] {
            let mut body = formula_body();
            body.as_object_mut().expect("object").remove(key);
            assert!(extract(&body).await.is_err(), "{key} absent");
        }
    }

    /// A Sparte outside the column's `CHECK` list is a `422` at the door, not a
    /// constraint violation at the insert.
    #[tokio::test]
    async fn an_unknown_sparte_is_refused() {
        let mut body = formula_body();
        body["sparte"] = serde_json::json!("FERNWAERME");
        assert!(extract(&body).await.is_err());
    }
}
