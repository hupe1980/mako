use super::*;
use jiff::civil::date;
use rust_decimal::dec;
use serde_json::{Value, json};

const QUARTER: &str = "2026-07-14T08:00Z";

fn example() -> Value {
    let guide = include_str!("../../../../site/content/docs/services/netzbilanzd.md");
    let section = guide.split_once("### Redispatch Ausfallarbeit").unwrap().1;
    let block = section
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    serde_json::from_str(block).unwrap()
}

fn settlement(input: &Value) -> ApiResult<Settlement> {
    mako_service::json::from_value::<SettlementRequest>(input.clone())
        .unwrap()
        .settle(date(2026, 8, 7))
}

#[test]
fn the_operator_example_settles_and_rejects_missing_or_inadmissible_input() {
    let mut input = example();
    assert_eq!(settlement(&input).unwrap().total_kwh(), dec!(200));
    input["facts"]["kind"] = json!("solar");
    assert!(settlement(&input).is_err());
    input = example();
    input["case"]["rows"] = json!([]);
    assert!(settlement(&input).is_err());
    input["case"]["measure"]["end"] = json!("2036-07-14T10:15+02:00");
    assert!(matches!(settlement(&input), Err(ApiError::BadRequest(_))));
}

#[test]
fn the_effective_method_is_unambiguous_when_elections_repeat() {
    let mut input = example();
    let exact = json!({"kind":"initial","from":"2026-07-01","method":"exact"});
    let flat = json!({"kind":"initial","from":"2026-07-01","method":"flat_rate"});
    input["elections"] = json!([exact, exact]);
    assert_eq!(settlement(&input).unwrap().total_kwh(), dec!(200));
    for elections in [json!([flat, exact]), json!([exact, flat])] {
        input["elections"] = elections;
        let error = settlement(&input).unwrap_err();
        assert_eq!(error.code(), Some("redispatch_settlement_refused"));
        assert!(error.to_string().contains("2026-07-01"));
    }
}

#[test]
fn comparison_recomputes_the_named_capped_tr_and_reports_the_exact_boundary() {
    let a = TrId::from_base("D000000001").unwrap();
    let b = TrId::from_base("D000000002").unwrap();
    let mut second = example();
    second["case"]["rows"][0]["planned_kw"] = json!("1000");
    let mut farm = json!({
        "trs": [{"tr_id":b,"settlement":second},{"tr_id":a,"settlement":example()}],
        "connection_kw":"1000", "fed_in_kwh":[[QUARTER,"0"]]
    });
    let day = date(2026, 8, 7);
    let response = mako_service::json::from_value::<LocationRequest>(farm.clone())
        .unwrap()
        .settle(day)
        .unwrap();
    assert_eq!(response.tr_ids, [b.clone(), a.clone()]);
    assert_eq!(response.location.total_kwh(), dec!(250));
    let ours = response.location.trs()[1].total_kwh();
    assert!(ours < dec!(200));
    for (delta, threshold) in [(dec!(99.999), false), (dec!(100), true), (dec!(-100), true)] {
        let input = json!({"basis":{"location":{"location":farm,"tr_id":a}}, "theirs_kwh":[[QUARTER,ours+delta]]});
        let result = mako_service::json::from_value::<CompareRequest>(input)
            .unwrap()
            .compare(day)
            .unwrap();
        assert_eq!(result.comparison.ours_total_kwh, ours);
        assert_eq!(result.clearing_threshold_reached, threshold);
        assert!(!result.agrees);
    }
    farm["trs"][0]["tr_id"] = json!(a);
    assert!(
        mako_service::json::from_value::<LocationRequest>(farm)
            .unwrap()
            .settle(day)
            .is_err()
    );
}

#[test]
fn wind_uses_berlin_months_dated_weather_and_the_nearest_window() {
    let mut input = example();
    input["case"]["measure"] =
        json!({"start":"2026-06-30T22:00Z","end":"2026-06-30T22:15Z","direction":"negative"});
    input["facts"]["kind"] = json!("wind_onshore");
    input["case"]["plant"]["kind"] = json!("wind_onshore");
    input["case"]["method"] = json!("simplified");
    let mut rows:Vec<_> = ["21:00", "21:15","21:30","21:45"].map(|t|
        json!({"quarter":format!("2026-06-30T{t}Z"), "actual_kw":"900","theoretical_kw":"1000"})).into();
    rows.push(json!({"quarter":"2026-06-30T22:00Z","theoretical_kw":"1000","limit":{"case":"toleration","actual_kw":"100"}}));
    input["case"]["rows"] = json!(rows);
    assert!(settlement(&input).is_err());
    input["weather"] = json!([{"month":"2026-07-01","evidence":{"origin":"operator","delivered_on":"2026-08-03"}}]);
    assert_eq!(settlement(&input).unwrap().total_kwh(), dec!(200));
    input["weather"][0]["evidence"]["delivered_on"] = json!("2026-08-07");
    assert!(settlement(&input).is_err());
    input["weather"][0]["evidence"] = json!({"origin":"substitute"});
    let request = mako_service::json::from_value::<SettlementRequest>(input).unwrap();
    assert!(request.settle(date(2026, 8, 6)).is_err());
    assert_eq!(
        request.settle(date(2026, 8, 7)).unwrap().total_kwh(),
        dec!(200)
    );
}

#[test]
fn unknown_keys_inside_native_tagged_variants_are_refused() {
    fn rejects(input: Value, field: &str) {
        let Err(error) = mako_service::json::from_value::<SettlementRequest>(input) else {
            panic!("accepted unknown field {field}");
        };
        assert!(
            error
                .to_string()
                .contains(&format!("unknown field `{field}`")),
            "{error}"
        );
    }

    let mut input = example();
    input["case"]["rows"][0]["limit"]["instructed_kw"] = json!("15");
    rejects(input, "instructed_kw");
    let mut input = example();
    input["weather"] = json!([{"month":"2026-07-01","evidence":{"origin":"operator","delivered_on":"2026-08-03","extra":false}}]);
    rejects(input, "extra");
    let mut input = example();
    input["weather"] = json!([{"month":"2026-07-01","evidence":{"origin":"substitute","delivered_on":"2026-08-03"}}]);
    rejects(input, "delivered_on");
    let mut input = example();
    input["elections"] =
        json!([{"kind":"annual","method":"exact","declared_on":"2025-11-15","from":"2026-01-01"}]);
    rejects(input, "from");
}

#[test]
fn wind_bin_uses_thirty_minutes_of_evidence_and_names_the_substitute() {
    let sample = json!({"speed_ms":"5","kw":"400","valid":true});
    let mut input = json!({
        "speed_ms":"5","curve_points":[["5","500"],["6","800"]],"cut_in_ms":"3","cut_out_ms":"25",
        "rated_kw":"1000","minutes_per_sample":10,"month":[sample,sample],
        "previous":[sample,sample,sample],"fed_in_kwh":"90","turbines_kwh":"100"
    });
    let factor = |input: &Value| {
        mako_service::json::from_value::<WindBinRequest>(input.clone())
            .unwrap()
            .factor()
            .unwrap()
    };
    input["following"] = json!([sample, sample, sample]);
    input["twelve_month_mean"] = json!([[10, "1.1"]]);
    let result = factor(&input);
    assert_eq!(result.power.source, bin::BinSource::PreviousMonth);
    assert_eq!(result.correction, dec!(0.72));
    input["month"].as_array_mut().unwrap().push(sample);
    assert_eq!(factor(&input).power.source, bin::BinSource::Month);
    input["month"] = json!([]);
    input["previous"] = json!([]);
    assert_eq!(factor(&input).power.source, bin::BinSource::FollowingMonth);
    input["following"] = json!([]);
    assert_eq!(factor(&input).power.source, bin::BinSource::TwelveMonthMean);
    input["twelve_month_mean"] = json!([]);
    assert_eq!(factor(&input).power.source, bin::BinSource::Default);
    input["minutes_per_sample"] = json!(0);
    let req = mako_service::json::from_value::<WindBinRequest>(input).unwrap();
    let Err(error) = req.factor() else {
        panic!("a sample without duration cannot provide wind evidence");
    };
    assert!(error.to_string().contains("minutes_per_sample"));
}

#[test]
fn overflow_and_missing_rows_are_actionable_refusals() {
    let mut input = example();
    input["case"]["rows"][0]["planned_kw"] = json!(Decimal::MAX);
    input["case"]["rows"][0]["limit"]["actual_kw"] = json!(Decimal::MIN);
    assert!(settlement(&input).is_err());
    input = example();
    input["case"]["rows"] = json!([]);
    let error = settlement(&input).unwrap_err();
    use axum::response::IntoResponse;
    assert_eq!(
        error.into_response().status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
}

fn settlement_router() -> axum::Router {
    use axum::routing::post;
    use mako_service::cedar::CedarEnforcer;

    let cfg: NetzbilanzConfig = serde_json::from_value(json!({
        "database":{"url":"postgres://localhost/netzbilanzd"},"tenant":"grid",
        "marktd_url":"http://localhost:9180","marktd_api_key":"test",
        "makod_url":"http://localhost:8080","makod_api_key":"test"
    }))
    .unwrap();
    let policy =
        CedarEnforcer::from_policy_str(include_str!("../../policies/netzbilanzd.cedar")).unwrap();
    axum::Router::new()
        .route("/kf-bin", post(post_ausfallarbeit_kf_bin))
        .route("/compute", post(post_ausfallarbeit_compute))
        .route("/location", post(post_ausfallarbeit_location))
        .route("/compare", post(post_ausfallarbeit_compare))
        .layer(Extension(Arc::new(policy)))
        .layer(Extension(Arc::new(cfg)))
}

async fn post_settlement(
    router: axum::Router,
    path: &str,
    tenant: &str,
    input: Value,
) -> (axum::http::StatusCode, Value) {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use mako_service::oidc::OidcVerifier;
    use tower::ServiceExt;

    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(input.to_string()))
        .unwrap();
    let response = router
        .layer(Extension(OidcVerifier::disabled(tenant)))
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_http_route_returns_the_trace_and_refuses_another_tenant() {
    use axum::http::StatusCode;
    let router = settlement_router();
    for (tenant, expected) in [("grid", StatusCode::OK), ("other", StatusCode::FORBIDDEN)] {
        let (status, body) = post_settlement(router.clone(), "/compute", tenant, example()).await;
        assert_eq!(status, expected);
        if expected == StatusCode::OK {
            assert_eq!(
                serde_json::from_value::<Decimal>(body["total_kwh"].clone()).unwrap(),
                dec!(200)
            );
        }
    }
}

#[tokio::test]
async fn location_refusals_identify_the_failing_member_and_preserve_issues() {
    use axum::http::StatusCode;
    let router = settlement_router();
    let a = TrId::from_base("D000000001").unwrap();
    let b = TrId::from_base("D000000002").unwrap();
    let mut farm = json!({
        "trs":[{"tr_id":a,"settlement":example()},{"tr_id":b,"settlement":example()}],
        "connection_kw":"1000","fed_in_kwh":[[QUARTER,"0"]]
    });
    let location_compare =
        |farm: &Value| json!({"basis":{"location":{"location":farm,"tr_id":a}},"theirs_kwh":[]});
    farm["trs"][1]["settlement"]["case"]["rows"] = json!([]);
    for (path, input) in [
        ("/location", farm.clone()),
        ("/compare", location_compare(&farm)),
    ] {
        let (status, body) = post_settlement(router.clone(), path, "grid", input).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["tr_id"], json!(b));
        assert_eq!(body["code"], "redispatch_settlement_refused");
        assert_eq!(body["issues"].as_array().unwrap().len(), 1);
    }
    let (status, denied) =
        post_settlement(router.clone(), "/compare", "other", location_compare(&farm)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(denied.get("tr_id").is_none());

    farm["trs"][1]["settlement"] = example();
    farm["fed_in_kwh"] = json!([]);
    let (status, shared) = post_settlement(router, "/location", "grid", farm).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(shared.get("tr_id").is_none());
    assert_eq!(shared["issues"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn structural_refusals_use_only_the_tr_identified_by_the_failure() {
    use axum::http::StatusCode;
    let a = TrId::from_base("D000000001").unwrap();
    let b = TrId::from_base("D000000002").unwrap();
    let member = json!({"tr_id": a, "settlement": example()});
    let farm = json!({"trs":[member], "connection_kw":"1000", "fed_in_kwh":[[QUARTER,"0"]]});
    let mut different = member.clone();
    different["tr_id"] = json!(b);
    different["settlement"]["case"]["measure"]["direction"] = json!("positive");
    let location = |trs: Value| {
        let mut body = farm.clone();
        body["trs"] = trs;
        body
    };
    let peer = |id: &TrId| {
        json!({"basis":{"location":{"location":farm,"tr_id":id}},
        "theirs_kwh":[[QUARTER,"1"],[QUARTER,"2"]]})
    };
    let router = settlement_router();
    for (path, body, expected) in [
        ("/location", location(json!([])), None),
        ("/location", location(json!([member, member])), Some(&a)),
        ("/location", location(json!([member, different])), Some(&b)),
        ("/compare", peer(&b), Some(&b)),
        ("/compare", peer(&a), Some(&a)),
    ] {
        let (status, error) = post_settlement(router.clone(), path, "grid", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            error.get("tr_id").cloned(),
            expected.map(|id| json!(id)),
            "{error}"
        );
    }
}

#[tokio::test]
async fn wind_bin_checks_every_mean_before_selecting_a_factor() {
    use axum::http::StatusCode;
    let router = settlement_router();
    let mut input = json!({
        "speed_ms":"5","curve_points":[["5","500"],["6","800"]],"cut_in_ms":"3","cut_out_ms":"25",
        "rated_kw":"1000","minutes_per_sample":10,"month":[],"fed_in_kwh":"90","turbines_kwh":"100"
    });
    for mean in [dec!(0), dec!(1.2)] {
        input["twelve_month_mean"] = json!([[11, "0.5"], [10, mean]]);
        let (status, body) =
            post_settlement(router.clone(), "/kf-bin", "grid", input.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_value::<Decimal>(body["correction"].clone()).unwrap(),
            mean * dec!(0.9)
        );
    }
    let sample = json!({"speed_ms":"5","kw":"400","valid":true});
    for (means, bin) in [
        (json!([[10, "0.8"], [10, "1.2"]]), 10),
        (json!([[10, "1.2"], [10, "0.8"]]), 10),
        (json!([[11, "0.5"], [11, "0.5"]]), 11),
        (json!([[-1, "0.5"]]), -1_i64),
        (json!([[4294967296_i64, "0.5"]]), 4294967296_i64),
        (json!([[11, "-0.1"]]), 11),
    ] {
        input["twelve_month_mean"] = means;
        for month in [json!([]), json!([sample, sample, sample])] {
            input["month"] = month;
            let (status, body) =
                post_settlement(router.clone(), "/kf-bin", "grid", input.clone()).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(body["code"], "redispatch_invalid_wind_bin_mean");
            assert_eq!(body["bin"], bin);
        }
    }
    let (status, body) = post_settlement(router, "/kf-bin", "other", input).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("bin").is_none());
}

/// `P_VZ,ist × P_theo,i ÷ P_VZ,theo` is exact for 1 × 3 ÷ 3. Dividing first
/// leaves 0,999… and settles short of (1 − P_lim) × ¼ h.
#[test]
fn the_comparison_ratio_multiplies_before_it_divides() {
    use bilarem::wind::{Correction, ExactInputs, exact};
    let quarter = exact(&ExactInputs {
        theoretical_kw: dec!(3),
        correction: Correction::Ratio {
            actual_kw: dec!(1),
            theoretical_kw: dec!(3),
        },
        market_kw: None,
        available_kw: None,
        limit_kw: dec!(0.2),
        rated_kw: dec!(10),
    })
    .unwrap();
    assert_eq!(quarter.kwh(), dec!(0.2));
}
