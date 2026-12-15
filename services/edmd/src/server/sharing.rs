//! §42c EnWG energy sharing: VZW allocation and readiness report.

use super::*;
use crate::calendar::{as_time, as_timestamp};
use metering::allocation::community::{AllocationError, AllocationSource, ShareRounding};
use time::format_description::well_known::Rfc3339;

// ── §42b / §42c community allocation ──────────────────────────────────────────

/// Window of complete quarter hours to allocate.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct SharingTimeParams {
    /// Inclusive RFC 3339 quarter-hour boundary. Defaults to 31 days before the end.
    from: Option<String>,
    /// Exclusive RFC 3339 quarter-hour boundary. Defaults to the last completed quarter's end.
    to: Option<String>,
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct ParticipantParams {
    /// Inclusive RFC 3339 quarter-hour boundary.
    from: Option<String>,
    /// Exclusive RFC 3339 quarter-hour boundary.
    to: Option<String>,
    /// Plant MeLo named by the participant's agreement.
    #[param(value_type = Option<String>)]
    community_id: Option<metering::MeloId>,
}

#[must_use = "sharing requires aligned window boundaries"]
pub(super) fn sharing_window(
    from: Option<&str>,
    to: Option<&str>,
) -> ApiResult<(OffsetDateTime, OffsetDateTime)> {
    use metering::{DayBoundary, Resolution};

    let quarter = |at| DayBoundary::Strom.bucket(as_timestamp(at).ok()?, Resolution::QUARTER_HOUR);
    let default_end = quarter(OffsetDateTime::now_utc())
        .ok_or_else(|| ApiError::bad_request("the current day is outside the metering calendar"))?
        .start();
    let (from, to) = read_window_ending_at(from, to, as_time(default_end))
        .map_err(|err| ApiError::bad_request(err.0))?;
    if [from, to]
        .into_iter()
        .any(|at| quarter(at).is_none_or(|slot| as_time(slot.start()) != at))
    {
        return Err(ApiError::bad_request("sharing allocation requires quarter-hour boundaries")
            .with_code("sharing_window_unaligned")
            .with_fields(serde_json::json!({"from":from.format(&time::format_description::well_known::Rfc3339).map_err(ApiError::internal)?,
                "until":to.format(&time::format_description::well_known::Rfc3339).map_err(ApiError::internal)?})));
    }
    Ok((from, to))
}

fn unavailable_quarter(
    malo: &metering::MaloId,
    melo: &metering::MeloId,
    direction: metering::Direction,
    at: OffsetDateTime,
) -> ApiError {
    ApiError::unprocessable(
        "a complete series of billable electricity quarters is required for sharing",
    )
    .with_code("sharing_quarter_unavailable")
    .with_fields(serde_json::json!({
        "malo_id": malo.as_str(), "melo_id": melo.as_str(), "direction": direction.as_str(),
        "interval_from": at.format(&Rfc3339).ok(),
    }))
}

/// Project the named meter onto the electricity settlement grid.
#[must_use = "incomplete quarters cannot be allocated"]
async fn sharing_series(
    state: &HandlerState,
    malo: &metering::MaloId,
    melo: &metering::MeloId,
    direction: metering::Direction,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> ApiResult<metering::Series> {
    use metering::{DayBoundary, MeterInterval, Resolution, Series};

    let (_, intervals) = melo_energy(
        state,
        malo,
        melo,
        direction,
        (from, to),
        VirtualReadKind::CommunityShare,
    )
    .await?;
    let grid = DayBoundary::Strom;
    let mut slots = Vec::<MeterInterval>::with_capacity(intervals.len());
    for iv in intervals {
        // End the usable prefix at a malformed slot. The allocator compares that
        // gap with every other meter's gaps before it identifies the first one.
        if grid
            .bucket(iv.from(), Resolution::QUARTER_HOUR)
            .is_none_or(|slot| slot.range() != (iv.from(), iv.to()))
        {
            slots.pop_if(|last| last.to() > iv.from());
            break;
        }
        // Tariff projection can select a different OBIS channel in each quarter.
        slots.push(
            MeterInterval::new(iv.from(), iv.to(), iv.value(), iv.quality())
                .map_err(ApiError::internal)?,
        );
    }
    Series::new(Resolution::QUARTER_HOUR, grid, slots).map_err(ApiError::internal)
}

/// Rule dates are inclusive Berlin dates, measurement windows are half-open instants.
fn sharing_days(from: OffsetDateTime, to: OffsetDateTime) -> (time::Date, time::Date) {
    (
        mako_fristen::berlin_date(from),
        mako_fristen::berlin_date(to - time::Duration::nanoseconds(1)),
    )
}

#[derive(sqlx::FromRow)]
struct CommunityRule {
    virtual_malo_id: String,
    rule_json: sqlx::types::Json<crate::domain::virtual_meter::VirtualMeterRule>,
    display_name: Option<String>,
    legal_basis: Option<String>,
    valid_from: time::Date,
    valid_to: Option<time::Date>,
    roster_unavailable: bool,
}

/// Participants, plant order and the settled balances for one agreement.
pub(crate) struct CommunityAllocation {
    /// The first plant's series supplies the resolved interval grid.
    pub(crate) plant: metering::Series,
    plant_malo: metering::MaloId,
    /// The validated window, per-meter totals and interval shares.
    pub(crate) allocation: metering::allocation::sharing::SharingAllocation,
    /// `(virtual_malo_id, display_name, tenant MeLo)` per participant.
    pub(crate) participants: Vec<(String, String, metering::MeloId)>,
    /// The key every participant's rule carries.
    pub(crate) key: metering::allocation::community::AllocationKey,
    /// The regime the first participant names.
    pub(crate) legal_basis: Option<String>,
}

/// Allocate the community around `plant` over `[from, to)`.
///
/// The community is every `COMMUNITY_SHARE` rule naming this plant, one per
/// participant. They must agree on the key and on where the plant's readings
/// are filed: two keys for one community are two different allocations, and
/// running either would bill the participants of the other wrongly.
///
/// A participant’s credited share is capped by its interval consumption. The
/// residual is generation remaining after every participant’s credit.
///
/// # Errors
///
/// A ready response: `404` for a plant no rule names, `422` for rules that
/// disagree or series that do not share a grid, `500` for a failed read.
pub(crate) async fn community_allocation(
    state: &HandlerState,
    plant: &metering::MeloId,
    virtual_malo_id: Option<&str>,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> Result<CommunityAllocation, axum::response::Response> {
    use crate::domain::virtual_meter::VirtualMeterRule;

    let unprocessable = |error: String| {
        ApiError::unprocessable_with(error, serde_json::json!({ "community_id": plant.as_str() }))
            .into_response()
    };

    let (first_day, last_day) = sharing_days(from, to);
    let rows = sqlx::query_as::<_, CommunityRule>(
        r"SELECT virtual_malo_id, rule_json, display_name, legal_basis, valid_from, valid_to,
             sharing_unavailable && daterange($3, $4, '[]') AS roster_unavailable
          FROM virtual_meter_configs
          WHERE tenant = $2
            AND rule_type = 'COMMUNITY_SHARE'
            AND rule_json->'COMMUNITY_SHARE'->>'plant' = $1
            AND valid_from <= $4 AND (valid_to IS NULL OR valid_to >= $3)
          ORDER BY virtual_malo_id",
    )
    .bind(plant.as_str())
    .bind(&state.tenant)
    .bind(first_day)
    .bind(last_day)
    .fetch_all(state.repo.pool())
    .await
    .map_err(|e| {
        ApiError::internal(
            anyhow::Error::from(e).context(format!("community query failed (plant {plant})")),
        )
        .into_response()
    })?;
    if rows.is_empty() {
        return Err(ApiError::not_found(
            "no community participants are configured against this plant",
        )
        .with_fields(serde_json::json!({
            "community_id": plant.as_str(),
            "hint": "`community_id` is the shared plant's MeLo. Create one rule per \
                     participant via POST /api/v1/virtual with a COMMUNITY_SHARE \
                     rule_json naming it as `plant`.",
        }))
        .into_response());
    }

    if let Some(id) = virtual_malo_id
        && !rows.iter().any(|row| row.virtual_malo_id == id)
    {
        return Err(
            ApiError::not_found("the sharing rule is inactive in the requested window")
                .into_response(),
        );
    }
    let legal_basis = rows[0].legal_basis.clone();
    let mut key = None;
    let mut plant_malo = None;
    let mut rosters = None;
    let mut participants = Vec::with_capacity(rows.len());
    let mut tenant_malos = Vec::with_capacity(rows.len());
    for row in rows {
        if row.roster_unavailable {
            return Err(ApiError::unprocessable(
                "the recorded sharing roster is unavailable for the requested dates",
            )
            .with_code("sharing_roster_unavailable")
            .with_fields(serde_json::json!({"community_id": plant.as_str()}))
            .into_response());
        }
        if row.valid_from > first_day || row.valid_to.is_some_and(|end| end < last_day) {
            return Err(ApiError::unprocessable("the sharing roster changes within the requested window")
                .with_code("sharing_roster_changes")
                .with_fields(serde_json::json!({ "community_id": plant.as_str(), "virtual_malo_id": row.virtual_malo_id,
                    "valid_from": row.valid_from.to_string(), "valid_to": row.valid_to.map(|day| day.to_string()) }))
                .into_response());
        }
        let VirtualMeterRule::CommunityShare {
            tenant,
            key: k,
            members,
            additional_plants,
            sources,
            ..
        } = row.rule_json.0
        else {
            return Err(ApiError::internal(anyhow::anyhow!(
                "invalid stored community rule for plant {plant}"
            ))
            .into_response());
        };
        if key.as_ref().is_some_and(|held| *held != k) {
            return Err(unprocessable(
                "the participants of this plant carry different allocation keys".to_owned(),
            ));
        }
        key = Some(k);
        let (Some(p), Some(t)) = (sources.get(plant), sources.get(&tenant)) else {
            return Err(unprocessable(format!(
                "a participant's rule names no MaLo for the plant or for {tenant}"
            )));
        };
        if plant_malo.as_ref().is_some_and(|held| held != p) {
            return Err(unprocessable(
                "the participants file the plant's readings under different MaLos".to_owned(),
            ));
        }
        let mut additional = Vec::with_capacity(additional_plants.len());
        for agreement in additional_plants {
            let malo = sources.get(&agreement.plant).copied().ok_or_else(|| {
                unprocessable(format!("missing source for plant {}", agreement.plant))
            })?;
            additional.push((agreement, malo));
        }
        let roster = (members, additional);
        if rosters.as_ref().is_some_and(|known| *known != roster) {
            return Err(unprocessable(
                "participants disagree on plant order, sources, members or keys".into(),
            ));
        }
        rosters = Some(roster);
        plant_malo = Some(*p);
        tenant_malos.push(*t);
        participants.push((
            row.virtual_malo_id,
            row.display_name.unwrap_or_default(),
            tenant,
        ));
    }
    let (Some(key), Some(plant_malo)) = (key, plant_malo) else {
        return Err(unprocessable(
            "no participant's rule could be read as a community share".to_owned(),
        ));
    };

    let plant_series = sharing_series(
        state,
        &plant_malo,
        plant,
        metering::Direction::Export,
        from,
        to,
    )
    .await
    .map_err(IntoResponse::into_response)?;
    let mut consumption = Vec::with_capacity(participants.len());
    for ((_, _, tenant), malo) in participants.iter().zip(&tenant_malos) {
        consumption.push(
            sharing_series(state, malo, tenant, metering::Direction::Import, from, to)
                .await
                .map_err(IntoResponse::into_response)?,
        );
    }
    let inputs: Vec<(metering::MeloId, &metering::Series)> = participants
        .iter()
        .zip(&consumption)
        .map(|((_, _, tenant), series)| (*tenant, series))
        .collect();
    let (Ok(start), Ok(end)) = (as_timestamp(from), as_timestamp(to)) else {
        return Err(unprocessable(
            "allocation window outside the metering calendar".to_owned(),
        ));
    };
    let (members, further) = rosters.unwrap_or_default();
    let members = members.unwrap_or_else(|| inputs.iter().map(|(id, _)| *id).collect());
    let mut series = Vec::with_capacity(further.len());
    for (agreement, malo) in &further {
        series.push(
            sharing_series(
                state,
                malo,
                &agreement.plant,
                metering::Direction::Export,
                from,
                to,
            )
            .await
            .map_err(IntoResponse::into_response)?,
        );
    }
    use metering::allocation::sharing::{Plant, SharingError, allocate};
    let plants: Vec<_> = std::iter::once(Plant {
        id: *plant,
        generation: &plant_series,
        members: &members,
        key: &key,
    })
    .chain(
        further
            .iter()
            .zip(&series)
            .map(|((agreement, _), generation)| Plant {
                id: agreement.plant,
                generation,
                members: &agreement.members,
                key: &agreement.key,
            }),
    )
    .collect();
    let allocated =
        allocate((start, end), &plants, &inputs, ShareRounding::Quantity).map_err(|error| {
            if let SharingError::Allocation(ref source) = error {
                let meter = match source {
                    AllocationError::Unavailable { meter, .. }
                    | AllocationError::TotalOverflow { meter } => Some(meter),
                    _ => None,
                };
                let (id, location) = match meter {
                    Some(AllocationSource::NamedPlant(id)) if id != plant => {
                        let Some((_, malo)) = further.iter().find(|(p, _)| p.plant == *id) else {
                            return unprocessable(error.to_string());
                        };
                        (id, malo)
                    }
                    _ => (plant, &plant_malo),
                };
                return allocation_refusal(
                    source.clone(),
                    plant,
                    (id, location),
                    participants
                        .iter()
                        .zip(&tenant_malos)
                        .map(|((_, _, id), malo)| (id, malo)),
                );
            }
            unprocessable(error.to_string())
        })?;
    Ok(CommunityAllocation {
        plant: plant_series,
        plant_malo,
        allocation: allocated,
        participants,
        key,
        legal_basis,
    })
}

/// The `(plant, tenant)` Messlokationen of every community whose
/// `COMMUNITY_SHARE` rule files its tenant's readings under `malo` — the
/// communities that MaLo takes part in, each once.
///
/// The match is on the tenant's own source, not on any source: the plant's
/// MaLo is named by every participant's rule and is no participant.
///
/// # Errors
///
/// A failed query, or a stored rule that no longer reads as one.
pub async fn community_participations(
    pool: &sqlx::PgPool,
    tenant: &str,
    malo: &metering::MaloId,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> anyhow::Result<Vec<(metering::MeloId, metering::MeloId)>> {
    use crate::domain::virtual_meter::VirtualMeterRule;
    use anyhow::Context as _;
    use sqlx::Row as _;

    let (first_day, last_day) = sharing_days(from, to);
    let rows = sqlx::query(
        r"SELECT rule_json
          FROM virtual_meter_configs
          WHERE tenant = $2
            AND rule_type = 'COMMUNITY_SHARE'
            AND rule_json->'COMMUNITY_SHARE'->'sources'
                  ->>(rule_json->'COMMUNITY_SHARE'->>'tenant') = $1
            AND valid_from <= $4 AND (valid_to IS NULL OR valid_to >= $3)
          ORDER BY virtual_malo_id",
    )
    .bind(malo.as_str())
    .bind(tenant)
    .bind(first_day)
    .bind(last_day)
    .fetch_all(pool)
    .await
    .with_context(|| format!("participant query failed (MaLo {malo})"))?;
    let mut found: Vec<(metering::MeloId, metering::MeloId)> = Vec::new();
    for row in &rows {
        let rule_json: serde_json::Value = row.try_get("rule_json")?;
        let rule = VirtualMeterRule::from_json(&rule_json).with_context(|| {
            format!("a stored community rule sourcing MaLo {malo} could not be read")
        })?;
        if let VirtualMeterRule::CommunityShare { plant, tenant, .. } = rule
            && !found.contains(&(plant, tenant))
        {
            found.push((plant, tenant));
        }
    }
    Ok(found)
}

/// A participant's capped credits and the balances that bound them, in decimal kWh.
#[derive(serde::Serialize, utoipa::ToSchema)]
struct ParticipantAllocation {
    malo_id: String,
    community_id: String,
    tenant_melo_id: String,
    key: serde_json::Value,
    /// Inclusive RFC 3339 instant.
    from: String,
    /// Exclusive RFC 3339 instant.
    to: String,
    interval_count: usize,
    allocated_kwh: String,
    /// Participant demand after clamping each quarter at zero.
    consumption_kwh: String,
    /// Demand left after the credit.
    net_grid_draw_kwh: String,
    /// Signed generation across all contracted plants.
    total_production_kwh: String,
    /// Generation clamped at zero per plant and quarter.
    total_pool_kwh: String,
    /// Credits across all participants.
    total_allocated_kwh: String,
    /// Community pool left after all credits.
    unallocated_kwh: String,
    trace: AllocationTrace,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
struct AllocationTrace {
    /// First quarter in UTC.
    from: String,
    step_minutes: u8,
    unit: &'static str,
    /// One allocated quantity per quarter in chronological order.
    values: Vec<String>,
}

/// Get a participant's quarter-hour allocation for billing.
///
/// Supply the plant MeLo as `community_id` when the MaLo belongs to several communities.
#[utoipa::path(
    get,
    path = "/api/v1/sharing/participants/{malo_id}/allocation",
    tag = "sharing",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), ParticipantParams),
    responses(
        (status = 200, description = "Participant credit and community totals", body = ParticipantAllocation),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 404, description = "Not found", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_participant_allocation(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Query(params): Query<ParticipantParams>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(
        &claims.principal(),
        "read-timeseries",
        state.tenant.as_str(),
    ) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (from, to) = match sharing_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    let malo: metering::MaloId = match malo_id.parse() {
        Ok(m) => m,
        Err(e) => return ApiError::bad_request(format!("malo_id: {e}")).into_response(),
    };

    let mut found =
        match community_participations(state.repo.pool(), &state.tenant, &malo, from, to).await {
            Ok(found) => found,
            Err(e) => return ApiError::internal(e).into_response(),
        };
    if let Some(plant) = params.community_id {
        found.retain(|(candidate, _)| *candidate == plant);
    }
    let (plant, tenant) = match found.as_slice() {
        [] => {
            return ApiError::not_found("no community names this MaLo as a participant")
                .with_fields(serde_json::json!({ "malo_id": malo.as_str() }))
                .into_response();
        }
        [one] => *one,
        many => {
            return ApiError::unprocessable_with(
                "the MaLo is a participant of more than one community; one invoice credits \
                 one community's allocation"
                    .to_owned(),
                serde_json::json!({
                    "malo_id": malo.as_str(),
                    "communities": many.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
                }),
            )
            .into_response();
        }
    };

    let community = match community_allocation(&state, &plant, None, from, to).await {
        Ok(c) => c,
        Err(response) => return response,
    };
    participant_document(&community, &plant, &tenant, &malo, from, to)
        .map(Json)
        .into_response()
}

fn allocation_refusal<'a>(
    error: AllocationError,
    community: &metering::MeloId,
    (plant, plant_malo): (&metering::MeloId, &metering::MaloId),
    mut participants: impl Iterator<Item = (&'a metering::MeloId, &'a metering::MaloId)>,
) -> axum::response::Response {
    let source = match &error {
        AllocationError::Unavailable { meter, .. } | AllocationError::TotalOverflow { meter } => {
            meter
        }
        _ => {
            return ApiError::unprocessable_with(
                error.to_string(),
                serde_json::json!({"community_id":community.as_str()}),
            )
            .into_response();
        }
    };
    let (melo, malo, direction) = match source {
        AllocationSource::NamedPlant(_) | AllocationSource::Plant => {
            (plant, plant_malo, metering::Direction::Export)
        }
        AllocationSource::Community => {
            return ApiError::unprocessable("community total exceeds the decimal range")
                .with_code("sharing_total_unrepresentable")
                .with_fields(serde_json::json!({"community_id":community.as_str(),"malo_id":plant_malo.as_str()}))
                .into_response();
        }
        AllocationSource::Participant(id) => {
            let Some((melo, malo)) = participants.find(|(melo, _)| *melo == id) else {
                return ApiError::internal(anyhow::anyhow!(
                    "allocation names an unknown participant"
                ))
                .into_response();
            };
            (melo, malo, metering::Direction::Import)
        }
    };
    if let AllocationError::Unavailable { reason, .. } = error {
        return unavailable_quarter(malo, melo, direction, as_time(reason.at())).into_response();
    }
    ApiError::unprocessable("sharing total exceeds the decimal range")
        .with_code("sharing_total_unrepresentable")
        .with_fields(
            serde_json::json!({"community_id":community.as_str(), "malo_id":malo.as_str()}),
        )
        .into_response()
}

fn signed_generation(
    balance: &metering::allocation::sharing::SharingBalance,
    plant: &metering::MeloId,
    malo: &metering::MaloId,
) -> ApiResult<rust_decimal::Decimal> {
    balance
        .plants
        .values()
        .try_fold(rust_decimal::Decimal::ZERO, |sum, plant| {
            ::billing::exact::add(sum, plant.generation)
        })
        .map_err(|_| {
            ApiError::unprocessable("combined generation exceeds the decimal range")
                .with_code("sharing_total_unrepresentable")
                .with_fields(
                    serde_json::json!({"community_id":plant.as_str(),"malo_id":malo.as_str()}),
                )
        })
}

fn participant_document(
    community: &CommunityAllocation,
    plant: &metering::MeloId,
    tenant: &metering::MeloId,
    malo: &metering::MaloId,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> ApiResult<ParticipantAllocation> {
    let totals = community.allocation.totals();
    let participant = totals.members.get(tenant).ok_or_else(|| {
        ApiError::unprocessable("the participant is absent from the resolved sharing roster")
            .with_code("sharing_roster_changes")
            .with_fields(serde_json::json!({"community_id":plant.as_str()}))
    })?;
    let values = community
        .allocation
        .rows()
        .iter()
        .map(|row| {
            row.balance
                .members
                .get(tenant)
                .map(|share| share.allocated.to_string())
                .ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!(
                        "allocation row lacks its resolved participant"
                    ))
                })
        })
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(ParticipantAllocation {
        malo_id: malo.as_str().to_owned(),
        community_id: plant.as_str().to_owned(),
        tenant_melo_id: tenant.as_str().to_owned(),
        key: serde_json::to_value(&community.key).map_err(ApiError::internal)?,
        from: from.format(&Rfc3339).map_err(ApiError::internal)?,
        to: to.format(&Rfc3339).map_err(ApiError::internal)?,
        interval_count: values.len(),
        allocated_kwh: participant.allocated.to_string(),
        consumption_kwh: participant.demand.to_string(),
        net_grid_draw_kwh: participant.supplementary_supply.to_string(),
        total_production_kwh: signed_generation(totals, plant, &community.plant_malo)?.to_string(),
        total_pool_kwh: totals.pool.to_string(),
        total_allocated_kwh: totals.allocated.to_string(),
        unallocated_kwh: totals.residual.to_string(),
        trace: AllocationTrace {
            from: from
                .to_offset(time::UtcOffset::UTC)
                .format(&Rfc3339)
                .map_err(ApiError::internal)?,
            step_minutes: 15,
            unit: "KWH",
            values,
        },
    })
}

/// `GET /api/v1/sharing/{community_id}/allocation?from=RFC3339&to=RFC3339`
///
/// The quarter-hour allocation for one § 42b / § 42c community: what the
/// shared plant produced in each interval, how much of it each participant
/// was allocated, and what fed the public grid.
///
/// **`community_id` is the plant's MeLo.** A `COMMUNITY_SHARE` rule is written
/// per participant and names the plant, so the community is the set of rules
/// sharing a plant.
///
/// § 42c EnWG defines **no** new MaKo process (BNetzA Mitteilung Nr. 73 vom
/// 07.07.2026, Az. BK6-06-009, endorsing the Dienstleistungsmodell), so this
/// computes the attribution on demand from stored reads and stored rules rather
/// than implementing a mandated exchange.
#[utoipa::path(
    get,
    path = "/api/v1/sharing/{community_id}/allocation",
    tag = "sharing",
    params(("community_id" = String, Path, description = "Energy-sharing community id"), SharingTimeParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Incomplete billable quarter-hour series or conflicting allocation rules", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_sharing_allocation(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(community_id): Path<String>,
    Query(params): Query<SharingTimeParams>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let (from, to) = match sharing_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    let plant: metering::MeloId = match community_id.parse() {
        Ok(m) => m,
        Err(e) => {
            return ApiError::bad_request(format!("community_id is the plant's MeLo: {e}"))
                .into_response();
        }
    };

    let community = match community_allocation(&state, &plant, None, from, to).await {
        Ok(c) => c,
        Err(response) => return response,
    };

    community_document(&community, &plant, from, to)
        .map(Json)
        .into_response()
}

fn community_document(
    community: &CommunityAllocation,
    plant: &metering::MeloId,
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> ApiResult<serde_json::Value> {
    let totals = community.allocation.totals();
    let mut allocations = Vec::with_capacity(community.participants.len());
    for (virtual_malo_id, display_name, tenant) in &community.participants {
        let participant = community
            .allocation
            .totals()
            .members
            .get(tenant)
            .ok_or_else(|| {
                ApiError::internal(anyhow::anyhow!("allocation lacks its resolved participant"))
            })?;
        let mut intervals: Vec<serde_json::Value> =
            Vec::with_capacity(community.allocation.rows().len());
        for row in community.allocation.rows() {
            let Some(share) = row.balance.members.get(tenant) else {
                return Err(ApiError::internal(anyhow::anyhow!(
                    "allocation row lacks its resolved participant"
                )));
            };
            intervals.push(serde_json::json!({
                "from": crate::calendar::as_time(row.from),
                "to": crate::calendar::as_time(row.to),
                "consumption_kwh": share.demand.to_string(),
                "metered_import_kwh": share.consumption.to_string(),
                "generation_kwh": signed_generation(&row.balance, plant, &community.plant_malo)?.to_string(),
                "net_grid_draw_kwh": share.supplementary_supply.to_string(),
                "allocated_kwh": share.allocated.to_string(),
                "quality": crate::store::quality_to_str(row.quality),
            }));
        }
        allocations.push(serde_json::json!({
            "virtual_malo_id": virtual_malo_id,
            "display_name": display_name,
            "tenant_melo_id": tenant.as_str(),
            "allocated_kwh": participant.allocated.to_string(),
            "interval_count": intervals.len(),
            "intervals": intervals,
        }));
    }

    let production_intervals: Vec<serde_json::Value> = community
        .allocation
        .rows()
        .iter()
        .map(|row| {
            Ok(serde_json::json!({
                "from": crate::calendar::as_time(row.from),
                "to": crate::calendar::as_time(row.to),
                "total_kwh": signed_generation(&row.balance, plant, &community.plant_malo)?.to_string(),
                "residual_kwh": row.balance.residual.to_string(),
                // The real flag, not a hardcoded MEASURED: a § 42c settlement has
                // to see that a slot of "production" is an Ersatzwert.
                "quality": crate::store::quality_to_str(row.quality),
                "plants": row.balance.plants,
            }))
        })
        .collect::<ApiResult<_>>()?;

    Ok(serde_json::json!({
            "community_id":         plant.as_str(),
            "plant_melo_id":        plant.as_str(),
            "plant_order": community.allocation.plant_order(),
            "legal_basis":          community.legal_basis.as_deref().unwrap_or(
                "§42c EnWG · §42b Abs. 5 EnWG (Pos()-Deckel) · BNetzA Mitteilung Nr. 73"),
            "key":                  serde_json::to_value(&community.key).map_err(ApiError::internal)?,
            "from":                 from.format(&Rfc3339).map_err(ApiError::internal)?,
            "to":                   to.format(&Rfc3339).map_err(ApiError::internal)?,
            "resolution":           community.plant.resolution().to_string(),
            "participant_count":    community.participants.len(),
            "total_production_kwh": signed_generation(totals, plant, &community.plant_malo)?.to_string(),
            "total_pool_kwh":       totals.pool.to_string(),
            // What the plant produced but nobody was allocated: it fed the grid.
            // § 42b Abs. 5 caps each tenant at their own consumption, so this is
            // a real remainder and not a rounding error.
            "unallocated_kwh":      totals.residual.to_string(),
            "total_allocated_kwh":  totals.allocated.to_string(),
            "production":           production_intervals,
            "participants":         allocations,
    }))
}

// ── §42c EnWG Energy-Sharing readiness report ─────────────────────────────────

/// Query parameters for `GET /api/v1/sharing/readiness`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharingReadinessParams {
    /// The Berlin calendar month to assess, `YYYY-MM`. Defaults to the last
    /// complete month.
    month: Option<String>,
    /// Comma-separated MaLo-IDs to assess. Defaults to every MaLo with readings
    /// in the month.
    malo_ids: Option<String>,
    /// Coverage threshold in percent. Defaults to
    /// [`metering::allocation::sharing::DEFAULT_COVERAGE_THRESHOLD_PCT`].
    min_coverage_pct: Option<u8>,
}

/// Per-point delivery verdict in the readiness report.
#[derive(Debug, serde::Serialize)]
pub(crate) struct SharingReadinessItem {
    malo_id: String,
    /// `DELIVERING` · `INSUFFICIENT` · `ABSENT`.
    delivery: String,
    /// The dominant register's observed grid (`PT15M`), when it has one.
    resolution: Option<String>,
    /// Billable quarter-hours of the month delivered, in percent.
    coverage_pct: Option<rust_decimal::Decimal>,
    reading_count: u64,
    /// Why the point is not delivering a conforming series.
    reasons: Vec<String>,
    /// What an operator must do next.
    required_action: String,
}

/// `GET /api/v1/sharing/readiness`
///
/// Fleet report: which delivery points are **actually** producing the
/// quarter-hour series that §42c Abs. 1 EnWG requires.
///
/// This is the delivery half of the §42c readiness question. `marktd`'s
/// `GET /api/v1/melos/{id}/sharing-eligibility` answers the capability half from
/// device master data. Read together they separate the two states an operator
/// must act on differently:
///
/// - **capable but not delivering** — the meter supports Zählerstandsgangmessung
///   but none is configured; order the configuration, not a meter.
/// - **not capable** — needs an iMSys rollout or an RLM conversion.
///
/// The verdict is `metering::allocation::sharing::assess_delivery` over one
/// Berlin calendar month: the dominant energy register as a series on its
/// observed grid, billable quarter-hours against the quarter-hours the month
/// holds (2 972, 2 976 or 2 980 across DST). A register that is not one series
/// is insufficient, with the defect as its reason.
#[utoipa::path(
    get,
    path = "/api/v1/sharing/readiness",
    tag = "sharing",
    params(SharingReadinessParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_sharing_readiness(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Query(params): Query<SharingReadinessParams>,
) -> impl IntoResponse {
    use metering::allocation::sharing::{
        DEFAULT_COVERAGE_THRESHOLD_PCT, Delivery, assess_delivery,
    };
    use rust_decimal::Decimal;
    use time::format_description::well_known::Rfc3339;

    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let unprocessable = |error: String| ApiError::unprocessable(error).into_response();

    let now = OffsetDateTime::now_utc();
    let (year, month) = match params.month.as_deref() {
        Some(raw) => {
            let parsed = raw.split_once('-').and_then(|(y, m)| {
                Some((
                    y.parse::<i32>().ok()?,
                    time::Month::try_from(m.parse::<u8>().ok()?).ok()?,
                ))
            });
            match parsed {
                Some(ym) => ym,
                None => return unprocessable(format!("month {raw:?} is not YYYY-MM")),
            }
        }
        None => {
            let today = mako_fristen::berlin_date(now);
            let first = today.replace_day(1).unwrap_or(today);
            let last_month = first.previous_day().unwrap_or(first);
            (last_month.year(), last_month.month())
        }
    };
    let Some(period) = i16::try_from(year)
        .ok()
        .and_then(|year| metering::DayBoundary::Strom.month(year, month as i8))
    else {
        return unprocessable(format!(
            "{year}-{month} lies outside the supported calendar"
        ));
    };
    let (from, to) = period.range();

    let threshold = params
        .min_coverage_pct
        .unwrap_or(DEFAULT_COVERAGE_THRESHOLD_PCT);
    if threshold > 100 {
        return unprocessable(format!("min_coverage_pct {threshold} is above 100"));
    }

    let explicit: Option<Vec<String>> = params.malo_ids.as_deref().map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    });

    // Resolve the candidate set: explicit list, or every MaLo with readings.
    // The "all MaLos with readings" scan is cross-MaLo, so it runs over
    // meterstore's version-resolved relation (Pattern B) rather than edmd's pool.
    let malo_ids: Vec<String> = match explicit {
        Some(ids) => ids,
        None => {
            let store = state.repo.store();
            let sql = format!(
                r#"SELECT DISTINCT "malo_id"
                     FROM "{table}"
                    WHERE "tenant" = $1 AND "from" >= $2 AND "to" <= $3
                    ORDER BY "malo_id""#,
                table = store.resolved_table(),
            );
            match store
                .query_with_params(
                    &sql,
                    vec![
                        datafusion::scalar::ScalarValue::Utf8(Some(resource_tenant.to_owned())),
                        ts_param(as_time(from)),
                        ts_param(as_time(to)),
                    ],
                )
                .await
                .and_then(|r| r.to_json())
            {
                Ok(rows) => rows
                    .iter()
                    .filter_map(|row| {
                        row.get("malo_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                    })
                    .collect(),
                Err(e) => {
                    tracing::warn!(error = %e, "sharing readiness: candidate scan failed");
                    return ApiError::internal(e).into_response();
                }
            }
        }
    };

    let window_secs = Decimal::from((to - from).as_secs().max(1));
    let mut items = Vec::with_capacity(malo_ids.len());

    for malo_id in &malo_ids {
        // Per-MaLo read through the repository (version-resolved,
        // tenant-scoped). A failed read must not abort the fleet report;
        // surface it as an explicit reason instead of silently dropping the
        // point.
        let reads = match state
            .repo
            .query(&TimeSeriesQuery {
                malo_id: malo_id.clone(),
                from: as_time(from),
                to: as_time(to),
                sparte: None,
                tenant: resource_tenant.to_owned(),
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(malo_id = %malo_id, error = %e, "sharing readiness: read query failed");
                items.push(SharingReadinessItem {
                    malo_id: malo_id.clone(),
                    delivery: "ABSENT".to_owned(),
                    resolution: None,
                    coverage_pct: None,
                    reading_count: 0,
                    reasons: vec![format!("Abfrage fehlgeschlagen: {e}")],
                    required_action: "edmd-Log prüfen".to_owned(),
                });
                continue;
            }
        };

        // Split per register before anything is measured: the question §42c
        // asks is whether the point delivers quarter-hour values at all, and a
        // point whose Lastgang is complete delivers them even if a secondary
        // register reports monthly. The dominant energy register — the one
        // carrying the most intervals — decides.
        let groups = crate::domain::register_groups(&reads);
        let reading_count = reads.iter().filter(|r| r.quality.is_billable()).count() as u64;
        let dominant = groups
            .into_iter()
            .filter(|g| {
                g.obis_code
                    .is_none_or(crate::domain::register::is_energy_register)
            })
            .max_by_key(|g| g.intervals.len());
        // A dominant register exists only where readings do, and they name
        // their Sparte: none is assumed for an empty window.
        let sparte = reads.first().map(|r| r.sparte);

        let (delivery, reasons, resolution, coverage_pct) = match dominant
            .zip(sparte)
            .map(|(g, sparte)| crate::domain::vee::series_of(sparte, g.intervals))
        {
            None => (
                Delivery::Absent,
                vec![
                    metering::allocation::sharing::Finding::NoReadings
                        .as_str()
                        .to_owned(),
                ],
                None,
                None,
            ),
            Some(Err(defect)) => (
                Delivery::Insufficient,
                vec![defect.code().to_owned()],
                None,
                None,
            ),
            Some(Ok(series)) => {
                let (delivery, findings) = assess_delivery(&series, period, threshold);
                let covered: i64 = series
                    .iter()
                    .filter(|iv| iv.quality().is_billable() && period.contains(iv.from()))
                    .map(|iv| (iv.to().min(to) - iv.from()).as_secs().max(0))
                    .sum();
                let coverage = (Decimal::from(covered) * Decimal::ONE_HUNDRED / window_secs)
                    .round_dp_with_strategy(
                        2,
                        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                    );
                (
                    delivery,
                    findings.iter().map(|f| f.as_str().to_owned()).collect(),
                    Some(series.resolution().to_string()),
                    Some(coverage),
                )
            }
        };

        let required_action = match delivery {
            Delivery::Delivering => "keine",
            Delivery::Insufficient => "Zählerstandsgangmessung konfigurieren bzw. Lücken klären",
            Delivery::Absent => "Messwertlieferung beim MSB beauftragen",
        };

        items.push(SharingReadinessItem {
            malo_id: malo_id.clone(),
            delivery: delivery.as_str().to_owned(),
            resolution,
            coverage_pct,
            reading_count,
            reasons,
            required_action: required_action.to_owned(),
        });
    }

    let delivering = items.iter().filter(|i| i.delivery == "DELIVERING").count();
    let assessed = items.len();
    let ready_pct = if assessed == 0 {
        Decimal::ZERO
    } else {
        (Decimal::from(delivering) * Decimal::ONE_HUNDRED / Decimal::from(assessed))
            .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
    };

    Json(serde_json::json!({
        "assessed_at":          now.format(&Rfc3339).unwrap_or_default(),
        "month":                format!("{year:04}-{:02}", u8::from(month)),
        "window_from":          from.to_string(),
        "window_to":            to.to_string(),
        "min_coverage_pct":     threshold,
        "points_assessed":      assessed,
        "points_delivering":    delivering,
        "points_insufficient":  items.iter().filter(|i| i.delivery == "INSUFFICIENT").count(),
        "points_absent":        items.iter().filter(|i| i.delivery == "ABSENT").count(),
        "ready_pct":            ready_pct,
        "legal_basis":          "§42c Abs. 1 EnWG i. V. m. §2 Satz 1 Nr. 27 MsbG",
        "note":                 "Lieferung, nicht Fähigkeit — Stammdaten-Eignung via marktd GET /api/v1/melos/{id}/sharing-eligibility",
        "items":                items,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::ShareRounding;
    use metering::allocation::community::{AllocationKey, allocate};
    use metering::{DayBoundary, MeloId, MeterInterval, QualityFlag, Resolution, Series};
    use rust_decimal::Decimal;
    use rust_decimal::dec;
    use time::macros::datetime;

    #[test]
    fn default_allocation_ends_at_a_complete_quarter_and_explicit_bounds_are_exact() {
        let before = time::OffsetDateTime::now_utc();
        let (from, to) = super::sharing_window(None, None).expect("default window");
        let latest = time::OffsetDateTime::now_utc();
        assert!(to <= latest && before - to < time::Duration::minutes(15));
        assert_eq!(to - from, super::DEFAULT_READ_WINDOW);
        assert_eq!(to.unix_timestamp_nanos() % (900 * 1_000_000_000), 0);
        let (from, to) = super::sharing_window(
            Some("2026-10-25T00:00:00+02:00"),
            Some("2026-10-26T00:00:00+01:00"),
        )
        .expect("Berlin autumn day");
        assert_eq!((to - from).whole_minutes() / 15, 100);
        assert!(
            super::sharing_window(
                Some("2026-07-01T00:00:00Z"),
                Some("2026-07-01T01:00:00.001Z")
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn a_window_total_overflow_identifies_the_affected_meter() {
        let plant = melo(1);
        let malo = "51238696012".parse().unwrap();
        let id = melo(2);
        use metering::allocation::sharing::{Plant, SharingError, allocate};
        let at = |minute| {
            crate::calendar::as_timestamp(
                datetime!(2026-06-01 12:00 UTC) + time::Duration::minutes(minute),
            )
            .unwrap()
        };
        let series = |value| {
            let slots = [0, 15]
                .into_iter()
                .map(|minute| {
                    MeterInterval::quarter_hour(at(minute), value, QualityFlag::Measured).unwrap()
                })
                .collect();
            Series::new(Resolution::QUARTER_HOUR, DayBoundary::Strom, slots).unwrap()
        };
        let supply = series(Decimal::ZERO);
        let demand = series(Decimal::MAX);
        let result = allocate(
            (at(0), at(30)),
            &[Plant {
                id: plant,
                generation: &supply,
                members: &[id],
                key: &AllocationKey::EqualShares,
            }],
            &[(id, &demand)],
            ShareRounding::Quantity,
        );
        let SharingError::Allocation(source) = result.unwrap_err() else {
            panic!("expected an allocation overflow")
        };
        let error = super::allocation_refusal(
            source,
            &plant,
            (&plant, &"51238696781".parse().unwrap()),
            std::iter::once((&id, &malo)),
        );
        assert_eq!(error.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let body = axum::body::to_bytes(error.into_body(), 4096).await.unwrap();
        let refusal: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["code"], "sharing_total_unrepresentable");
        assert_eq!(refusal["community_id"], plant.as_str());
        assert_eq!(refusal["malo_id"], malo.as_str());
    }

    fn one(kwh: Decimal) -> Series {
        let iv = MeterInterval::quarter_hour(
            crate::calendar::as_timestamp(datetime!(2026-06-01 12:00 UTC)).unwrap(),
            kwh,
            QualityFlag::Measured,
        )
        .expect("an interval");
        Series::new(Resolution::QUARTER_HOUR, DayBoundary::Strom, vec![iv]).expect("a series")
    }

    fn melo(n: u8) -> MeloId {
        format!("DE00012345678900000000000000000{n:02}")
            .parse()
            .expect("a MeLo")
    }

    #[test]
    fn a_three_way_split_multiplies_before_it_divides() {
        let plant = one(dec!(10));
        let tenants = [one(dec!(100)), one(dec!(100)), one(dec!(100))];
        let inputs: Vec<(MeloId, &Series)> = (1..=3).map(melo).zip(tenants.iter()).collect();
        for key in [AllocationKey::EqualShares, AllocationKey::Proportional] {
            let window = (
                crate::calendar::as_timestamp(datetime!(2026-06-01 12:00 UTC)).unwrap(),
                crate::calendar::as_timestamp(datetime!(2026-06-01 12:15 UTC)).unwrap(),
            );
            let rows = allocate(window, &plant, &inputs, &key, ShareRounding::Quantity)
                .expect("allocates");
            let row = &rows.rows()[0];
            for s in &row.shares {
                assert_eq!(s.allocated, dec!(3.333333), "{key:?}: {s:?}");
            }
            assert_eq!(row.residual, dec!(0.000001), "{key:?}");
            assert_eq!(row.allocated() + row.residual, row.pool(), "{key:?}");
        }
    }

    #[test]
    fn each_credit_is_capped_at_the_participants_consumption() {
        let plant = one(dec!(10));
        let tenants = [one(dec!(1)), one(dec!(100)), one(dec!(100))];
        let inputs: Vec<(MeloId, &Series)> = (1..=3).map(melo).zip(tenants.iter()).collect();
        let key = AllocationKey::EqualShares;
        let window = (
            crate::calendar::as_timestamp(datetime!(2026-06-01 12:00 UTC)).unwrap(),
            crate::calendar::as_timestamp(datetime!(2026-06-01 12:15 UTC)).unwrap(),
        );
        let rows =
            allocate(window, &plant, &inputs, &key, ShareRounding::Quantity).expect("allocates");
        let row = &rows.rows()[0];
        assert_eq!(row.shares[0].allocated, dec!(1));
        assert_eq!(row.shares[1].allocated, dec!(3.333333));
        assert_eq!(row.allocated() + row.residual, row.pool());
    }
}
