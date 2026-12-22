//! Authorized settlement and reconciliation of Redispatch measures.

use std::{collections::BTreeSet, sync::Arc};

use axum::Extension;
use bilarem::{
    Case, Location, Method, QuarterHour, Settlement,
    calendar::MaKo,
    deadlines::{WeatherOrigin, weather_data},
    method::{Election, Facts},
    settlement::Comparison,
    split::{Split, SplitKey},
    wind::{CertifiedCurve, bin},
};
use jiff::civil::Date;
use mako_service::{ApiError, ApiResult, Json, oidc::Claims};
use rubo4e::identifiers::TrId;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::config::NetzbilanzConfig;
use crate::handlers::{Authz, authorize};

#[cfg(test)]
mod tests;

type Cfg = Extension<Arc<NetzbilanzConfig>>;
type QuarterValues = Vec<(QuarterHour, Decimal)>;

// Bound the expanded measure too: a pair of timestamps can describe years of missing rows.
const MAX_QUARTERS: usize = 35_136;

pub(crate) fn check_size(count: usize) -> ApiResult<()> {
    if count > MAX_QUARTERS {
        return Err(ApiError::bad_request(format!(
            "request exceeds the {MAX_QUARTERS} quarter-hour limit"
        )));
    }
    Ok(())
}

fn today() -> ApiResult<Date> {
    mako_fristen::heute()
        .to_string()
        .parse()
        .map_err(ApiError::internal)
}

fn refused(error: bilarem::Error) -> ApiError {
    let refusal =
        ApiError::unprocessable(error.to_string()).with_code("redispatch_settlement_refused");
    if let bilarem::Error::Rows { issues } = error {
        refusal.with_fields(serde_json::json!({ "issues": issues }))
    } else {
        refusal
    }
}

fn for_tr(error: ApiError, tr_id: &TrId) -> ApiError {
    error.with_fields(serde_json::json!({ "tr_id": tr_id }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SettlementRequest {
    /// Native BilAReM case with measure, plant, method and quarter-hour rows.
    #[schema(value_type = Object)]
    case: Case,
    /// Plant kind, balancing model, metering and eligibility facts at the TR.
    #[schema(value_type = Object)]
    facts: Facts,
    #[serde(default)]
    /// Initial or annual method elections.
    #[schema(value_type = Vec<Object>)]
    elections: Vec<Election>,
    #[serde(default)]
    weather: Vec<MonthlyWeather>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct MonthlyWeather {
    /// First day of the Berlin calendar month (YYYY-MM-DD).
    #[schema(value_type = String)]
    month: Date,
    /// Operator delivery with delivered_on, or grid-operator substitute.
    #[schema(value_type = Object)]
    evidence: WeatherOrigin,
}

impl SettlementRequest {
    fn size(&self) -> usize {
        self.case.rows.len().max(self.case.measure.len())
    }

    fn settle(&self, as_of: Date) -> ApiResult<Settlement> {
        check_size(self.size())?;
        let case = &self.case;
        if case.plant.kind() != self.facts.kind {
            return Err(ApiError::unprocessable(
                "plant and method facts identify different plant kinds",
            ));
        }
        let needs_weather = case.plant.kind().is_fluctuating() && case.method != Method::FlatRate;
        let mut months = BTreeSet::new();
        let mut last_day = None;
        for quarter in case.measure.quarter_hours() {
            let day = quarter.berlin_date();
            if last_day != Some(day) {
                bilarem::method::check(&self.facts, &self.elections, case.method, day)
                    .map_err(refused)?;
                if needs_weather {
                    months.insert(day.first_of_month());
                }
                last_day = Some(day);
            }
        }
        for item in &self.weather {
            if !months.remove(&item.month) {
                return Err(ApiError::unprocessable(
                    "unexpected or duplicate weather month",
                ));
            }
            if matches!(item.evidence, WeatherOrigin::Operator { delivered_on } if delivered_on > as_of)
            {
                return Err(ApiError::unprocessable("weather delivery is in the future"));
            }
            weather_data(item.evidence, item.month, as_of, &MaKo).map_err(refused)?;
        }
        if let Some(month) = months.first() {
            return Err(ApiError::unprocessable(format!(
                "missing weather evidence for {month}"
            )));
        }
        case.settle().map_err(refused)
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct LocationTr {
    #[schema(value_type = String)]
    tr_id: TrId,
    settlement: SettlementRequest,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct LocationResponse {
    /// TR identifiers in the same order as the location settlements.
    #[schema(value_type = Vec<String>)]
    tr_ids: Vec<TrId>,
    /// Settled location, its capped TRs and per-quarter cap trace.
    #[schema(value_type = Object)]
    location: Location,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LocationRequest {
    trs: Vec<LocationTr>,
    #[schema(value_type = String)]
    connection_kw: Decimal,
    /// Pairs of quarter-hour timestamp and kWh.
    #[schema(value_type = Vec<(String, String)>)]
    fed_in_kwh: QuarterValues,
}

impl LocationRequest {
    fn settle(&self, as_of: Date) -> ApiResult<LocationResponse> {
        check_size(self.fed_in_kwh.len())?;
        let mut ids = BTreeSet::new();
        let mut budget = MAX_QUARTERS;
        for tr in &self.trs {
            if !ids.insert(&*tr.tr_id) {
                return Err(for_tr(
                    ApiError::unprocessable("duplicate TR at the location"),
                    &tr.tr_id,
                ));
            }
            budget = budget.checked_sub(tr.settlement.size()).ok_or_else(|| {
                ApiError::bad_request("location exceeds the settlement size limit")
            })?;
        }
        let settlements = self
            .trs
            .iter()
            .map(|tr| {
                tr.settlement
                    .settle(as_of)
                    .map_err(|error| for_tr(error, &tr.tr_id))
            })
            .collect::<ApiResult<Vec<_>>>()?;
        let location = bilarem::settle_location(&settlements, self.connection_kw, &self.fed_in_kwh)
            .map_err(|error| {
                if let bilarem::Error::NotOneLocation { index, .. } = &error
                    && let Some(tr) = self.trs.get(*index)
                {
                    return for_tr(refused(error), &tr.tr_id);
                }
                refused(error)
            })?;
        Ok(LocationResponse {
            location,
            tr_ids: self.trs.iter().map(|tr| tr.tr_id.clone()).collect(),
        })
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ComparisonBasis {
    Tr(Box<SettlementRequest>),
    Location {
        location: LocationRequest,
        #[schema(value_type = String)]
        tr_id: TrId,
    },
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareRequest {
    basis: ComparisonBasis,
    /// Pairs of quarter-hour timestamp and kWh.
    #[schema(value_type = Vec<(String, String)>)]
    theirs_kwh: QuarterValues,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CompareResponse {
    /// Per-quarter differences, missing quarters and signed totals.
    #[schema(value_type = Object)]
    comparison: Comparison,
    agrees: bool,
    clearing_threshold_reached: bool,
}

impl CompareRequest {
    fn compare(&self, as_of: Date) -> ApiResult<CompareResponse> {
        check_size(self.theirs_kwh.len())?;
        let comparison = match &self.basis {
            ComparisonBasis::Tr(tr) => {
                bilarem::compare(&tr.settle(as_of)?, &self.theirs_kwh).map_err(refused)
            }
            ComparisonBasis::Location { location, tr_id } => {
                let settled = location.settle(as_of)?;
                let tr = settled
                    .tr_ids
                    .iter()
                    .zip(settled.location.trs())
                    .find_map(|(id, settlement)| (id == tr_id).then_some(settlement))
                    .ok_or_else(|| {
                        for_tr(
                            ApiError::unprocessable("requested TR is absent from the location"),
                            tr_id,
                        )
                    })?;
                bilarem::compare(tr, &self.theirs_kwh)
                    .map_err(|error| for_tr(refused(error), tr_id))
            }
        }?;
        Ok(CompareResponse {
            agrees: comparison.agrees(),
            clearing_threshold_reached: comparison.clearing_threshold_reached(),
            comparison,
        })
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitRequest {
    #[schema(value_type = String)]
    value: Decimal,
    /// reference_yield, site_yield or installed_capacity.
    #[schema(value_type = String)]
    key: SplitKey,
    #[schema(value_type = Vec<String>)]
    weights: Vec<Decimal>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WindBinRequest {
    #[schema(value_type = String)]
    speed_ms: Decimal,
    /// Certified curve points (m/s, kW).
    #[schema(value_type = Vec<(String, String)>)]
    curve_points: Vec<(Decimal, Decimal)>,
    #[schema(value_type = String)]
    cut_in_ms: Decimal,
    #[schema(value_type = String)]
    cut_out_ms: Decimal,
    #[schema(value_type = String)]
    rated_kw: Decimal,
    #[schema(value_type = i64, minimum = 1, maximum = 4294967295_i64)]
    minutes_per_sample: u32,
    /// SCADA samples with speed_ms, kw and valid.
    #[schema(value_type = Vec<Object>)]
    month: Vec<bin::Sample>,
    #[serde(default)]
    /// SCADA samples with speed_ms, kw and valid.
    #[schema(value_type = Vec<Object>)]
    previous: Vec<bin::Sample>,
    #[serde(default)]
    /// SCADA samples with speed_ms, kw and valid.
    #[schema(value_type = Vec<Object>)]
    following: Vec<bin::Sample>,
    #[serde(default)]
    /// One nonnegative twelve-month mean factor per distinct bin index (0 through 4294967295).
    #[schema(value_type = Vec<(i64, String)>)]
    twelve_month_mean: Vec<(i64, Decimal)>,
    #[schema(value_type = String)]
    fed_in_kwh: Decimal,
    #[schema(value_type = String)]
    turbines_kwh: Decimal,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct WindBinResponse {
    /// Selected bin, factor and source.
    #[schema(value_type = Object)]
    power: bin::BinFactor,
    #[schema(value_type = String)]
    loss_factor: Decimal,
    #[schema(value_type = String)]
    correction: Decimal,
}

impl WindBinRequest {
    fn factor(&self) -> ApiResult<WindBinResponse> {
        check_size(
            self.month.len()
                + self.previous.len()
                + self.following.len()
                + self.curve_points.len()
                + self.twelve_month_mean.len(),
        )?;
        let mut means = Vec::with_capacity(self.twelve_month_mean.len());
        for &(index, mean) in &self.twelve_month_mean {
            let index = u32::try_from(index).map_err(|_| {
                ApiError::unprocessable("wind-bin index must fit an unsigned 32-bit integer")
                    .with_code("redispatch_invalid_wind_bin_mean")
                    .with_fields(serde_json::json!({ "bin": index }))
            })?;
            means.push((bin::Bin::from_index(index), mean));
        }
        let twelve_month_mean = bin::Factors::new(means).map_err(|error| match &error {
            bilarem::Error::DuplicateBin { bin }
            | bilarem::Error::NegativeBinFactor { bin, .. } => {
                ApiError::unprocessable(error.to_string())
                    .with_code("redispatch_invalid_wind_bin_mean")
                    .with_fields(serde_json::json!({ "bin": bin.index() }))
            }
            _ => refused(error),
        })?;
        let curve = CertifiedCurve::new(&self.curve_points, self.cut_in_ms, self.cut_out_ms)
            .map_err(refused)?;
        let factors = |samples: &[bin::Sample]| {
            let stats = bin::stats(samples, self.minutes_per_sample, &curve, self.rated_kw)?;
            bin::Factors::from_stats(&stats)
        };
        let power = bin::Sources {
            month: factors(&self.month).map_err(refused)?,
            previous_month: factors(&self.previous).map_err(refused)?,
            following_month: factors(&self.following).map_err(refused)?,
            twelve_month_mean,
        }
        .resolve(self.speed_ms, &curve)
        .map_err(refused)?;
        let loss_factor = bin::loss_factor(self.fed_in_kwh, self.turbines_kwh).map_err(refused)?;
        Ok(WindBinResponse {
            power,
            loss_factor,
            correction: bin::correction(power.factor, loss_factor).map_err(refused)?,
        })
    }
}

/// Settle one TR and return its quarter-hour trace.
///
/// # Errors
///
/// Refuses unauthorized requests, oversized inputs and inadmissible settlement data.
#[utoipa::path(post, path = "/api/v1/redispatch/ausfallarbeit/compute", tag = "redispatch",
    request_body = SettlementRequest,
    responses((status = 200, description = "Settle one TR and return its quarter-hour trace.", body = serde_json::Value),
        (status = 400, description = "Input exceeds the size limit", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "Input refused", body = ApiError)))]
pub async fn post_ausfallarbeit_compute(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<SettlementRequest>,
) -> ApiResult<Json<Settlement>> {
    authorize(&cedar, &claims, "compute-ausfallarbeit", &cfg.tenant)?;
    req.settle(today()?).map(Json)
}

/// Settle the TRs behind one Netzlokation and apply the shared connection cap.
///
/// # Errors
///
/// Refuses unauthorized requests, oversized inputs and inadmissible settlement data.
#[utoipa::path(post, path = "/api/v1/redispatch/ausfallarbeit/location", tag = "redispatch",
    request_body = LocationRequest,
    responses((status = 200, description = "Settle the TRs behind one Netzlokation and apply the shared connection cap.", body = LocationResponse),
        (status = 400, description = "Input exceeds the size limit", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "Input refused", body = ApiError)))]
pub async fn post_ausfallarbeit_location(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<LocationRequest>,
) -> ApiResult<Json<LocationResponse>> {
    authorize(&cedar, &claims, "compute-ausfallarbeit", &cfg.tenant)?;
    req.settle(today()?).map(Json)
}

/// Compare counterparty quarter hours with a computed TR settlement and report clearing eligibility.
///
/// # Errors
///
/// Refuses unauthorized requests, oversized inputs and inadmissible settlement data.
#[utoipa::path(post, path = "/api/v1/redispatch/ausfallarbeit/compare", tag = "redispatch",
    request_body = CompareRequest,
    responses((status = 200, description = "Compare counterparty quarter hours with a computed TR settlement and report clearing eligibility.", body = CompareResponse),
        (status = 400, description = "Input exceeds the size limit", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "Input refused", body = ApiError)))]
pub async fn post_ausfallarbeit_compare(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<CompareRequest>,
) -> ApiResult<Json<CompareResponse>> {
    authorize(&cedar, &claims, "compute-ausfallarbeit", &cfg.tenant)?;
    req.compare(today()?).map(Json)
}

/// Resolve an offshore wind bin from SCADA data and calculate its correction factor.
///
/// # Errors
///
/// Refuses unauthorized requests, oversized inputs and inadmissible settlement data.
#[utoipa::path(post, path = "/api/v1/redispatch/ausfallarbeit/kf-bin", tag = "redispatch",
    request_body = WindBinRequest,
    responses((status = 200, description = "Resolve an offshore wind bin from SCADA data and calculate its correction factor.", body = WindBinResponse),
        (status = 400, description = "Input exceeds the size limit", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "Input refused", body = ApiError)))]
pub async fn post_ausfallarbeit_kf_bin(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<WindBinRequest>,
) -> ApiResult<Json<WindBinResponse>> {
    authorize(&cedar, &claims, "compute-ausfallarbeit", &cfg.tenant)?;
    req.factor().map(Json)
}

/// Allocate a MaLo value across TRs using the selected yield or capacity weights.
///
/// # Errors
///
/// Refuses unauthorized requests, oversized inputs and inadmissible settlement data.
#[utoipa::path(post, path = "/api/v1/redispatch/ausfallarbeit/malo-split", tag = "redispatch",
    request_body = SplitRequest,
    responses((status = 200, description = "Allocate a MaLo value across TRs using the selected yield or capacity weights.", body = serde_json::Value),
        (status = 400, description = "Input exceeds the size limit", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "Input refused", body = ApiError)))]
pub async fn post_ausfallarbeit_malo_split(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<SplitRequest>,
) -> ApiResult<Json<Split>> {
    authorize(&cedar, &claims, "compute-ausfallarbeit", &cfg.tenant)?;
    check_size(req.weights.len())?;
    bilarem::split::pro_rata(req.value, req.key, &req.weights)
        .map_err(refused)
        .map(Json)
}
