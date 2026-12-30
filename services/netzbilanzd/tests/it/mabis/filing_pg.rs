//! A Bilanzierungsmonat filed end to end: `POST /api/v1/mabis/sync` against a
//! real database, with `edmd`, `marktd` and `makod` stood in for.
//!
//! What a run owes the BIKO is one BK-SZR (Kategorie A) per
//! Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp (BK6-24-174 Anlage 3
//! Tabelle 1, S. 8). The BIKO accepts a series that sums two Bilanzkreise, and
//! the BKV of each is billed on it, so these tests read what reached `makod`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Date, Duration, OffsetDateTime};

const GEBIET: &str = "11YMAKO-TEST-01U";
const KREIS_A: &str = "11XSUEDWESTSTRO8";
const KREIS_B: &str = "11YMAKO-QUALIT-5";
const ZP_A: &str = "DE0001112223334445556667778889990";
const ZP_B: &str = "DE0001112223334445556667778889991";
const ZP_A_EGS: &str = "DE0001112223334445556667778889992";

const MALO_1: &str = "51238696012";
const MALO_2: &str = "51238696020";
const MALO_3: &str = "51238696038";

const NB: &str = "VERTEILNETZBETREIBER";

/// What the three services hold, and what `makod` was sent.
#[derive(Default)]
struct Welt {
    bilanzierungen: Vec<Value>,
    zaehlpunkte: Vec<Value>,
    /// kWh per quarter-hour by MaLo and direction.
    lastgang: BTreeMap<(String, &'static str), Decimal>,
    /// The quarter-hour of the month `edmd` has no value for, by MaLo.
    luecke: BTreeMap<String, usize>,
    /// Zählpunkte `makod` answers with a 503.
    gestoert: BTreeSet<String>,
    gelesen: BTreeSet<String>,
    eingereicht: Vec<Value>,
}

type Geteilt = Arc<Mutex<Welt>>;

impl Welt {
    fn malo(&mut self, malo_id: &str, kreis: &str, zrt: &str, kwh: Decimal) -> &mut Value {
        let richtung = if zrt == "EGS" { "EINSPEISUNG" } else { "BEZUG" };
        self.lastgang.insert((malo_id.to_owned(), richtung), kwh);
        self.bilanzierungen.push(json!({
            "malo_id": malo_id, "bilanzierungsgebiet": GEBIET,
            "bilanzierungsbeginn": "2020-01-01T00:00:00+01:00", "bilanzierungsende": null,
            "bilanzkreis": kreis, "zeitreihentyp": zrt, "aggregationszustaendigkeit": NB,
        }));
        self.bilanzierungen.last_mut().expect("just pushed")
    }

    fn zaehlpunkt(&mut self, kreis: &str, zrt: &str, zp: &str) {
        self.zaehlpunkte.push(json!({
            "bilanzierungsgebiet": GEBIET, "bilanzkreis": kreis, "zeitreihentyp": zrt,
            "mabis_zp_id": zp, "aktiviert_ab": "2020-01-01", "deaktiviert_ab": null,
        }));
    }
}

/// Two Marktlokationen of one Bilanzierungsgebiet, in two Bilanzkreise.
fn zwei_bilanzkreise() -> Welt {
    let mut w = Welt::default();
    w.malo(MALO_1, KREIS_A, "LGS", Decimal::from(2));
    w.malo(MALO_2, KREIS_B, "LGS", Decimal::from(5));
    w.zaehlpunkt(KREIS_A, "LGS", ZP_A);
    w.zaehlpunkt(KREIS_B, "LGS", ZP_B);
    w
}

async fn billing_periods(State(w): State<Geteilt>) -> Json<Value> {
    let w = w.lock().unwrap();
    let malos: BTreeSet<&String> = w.lastgang.keys().map(|(m, _)| m).collect();
    let rows: Vec<Value> = malos
        .into_iter()
        .map(|m| json!({ "malo_id": m, "sparte": "STROM" }))
        .collect();
    Json(json!({ "billing_periods": rows, "weiter": null }))
}

async fn energy(
    State(w): State<Geteilt>,
    Path(malo_id): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut w = w.lock().unwrap();
    w.gelesen.insert(malo_id.clone());
    let kwh = w
        .lastgang
        .iter()
        .find(|((m, r), _)| *m == malo_id && *r == q["direction"])
        .map(|(_, kwh)| *kwh);
    let at = |key: &str| OffsetDateTime::parse(&q[key], &Rfc3339).unwrap();
    let (from, to) = (at("from"), at("to"));
    let slots = usize::try_from((to - from).whole_minutes() / 15).unwrap();
    let intervals: Vec<Value> = kwh
        .into_iter()
        .flat_map(|kwh| (0..slots).map(move |i| (i, kwh)))
        .filter(|(i, _)| w.luecke.get(&malo_id) != Some(i))
        .map(|(i, kwh)| {
            let start = from + Duration::minutes(15) * u32::try_from(i).unwrap();
            json!({
                "start": start.format(&Rfc3339).unwrap(),
                "end": (start + Duration::minutes(15)).format(&Rfc3339).unwrap(),
                "kwh": kwh.to_string(), "quality": "MEASURED",
            })
        })
        .collect();
    Json(json!({ "intervals": intervals }))
}

async fn commands(
    State(w): State<Geteilt>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let mut w = w.lock().unwrap();
    let zp = body["payload"]["mabis_zp_id"].as_str().unwrap().to_owned();
    if w.gestoert.contains(&zp) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    w.eingereicht.push(body["payload"].clone());
    let n = w.eingereicht.len();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "accepted", "message_ref": format!("MSCONS{n}"),
            "process_id": uuid::Uuid::from_u128(n as u128),
        })),
    ))
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// netzbilanzd on its own database, with its three peers.
struct Aufbau {
    base: String,
    welt: Geteilt,
    http: reqwest::Client,
    period: (Date, Date),
    db: mako_test_support::postgres::Database,
}

impl Aufbau {
    async fn neu(welt: Welt) -> Self {
        let welt = Arc::new(Mutex::new(welt));
        let peer = serve(
            Router::new()
                .route("/api/v1/billing-periods", get(billing_periods))
                .route("/api/v1/energy/{malo}", get(energy))
                .route(
                    "/api/v1/bilanzierungen",
                    get(|State(w): State<Geteilt>| async move {
                        let rows = w.lock().unwrap().bilanzierungen.clone();
                        Json(json!({ "bilanzierungen": rows, "weiter": null }))
                    }),
                )
                .route(
                    "/api/v1/mabis-zp",
                    get(|State(w): State<Geteilt>| async move {
                        Json(Value::from(w.lock().unwrap().zaehlpunkte.clone()))
                    }),
                )
                .route("/api/v1/commands", post(commands))
                .fallback(|| async { StatusCode::OK })
                .with_state(Arc::clone(&welt)),
        )
        .await;
        let db = crate::pg_pool().await;
        let app = mako_service::service::build_for_test_on::<netzbilanzd::Netzbilanzd>(
            crate::router_builds::mabis_config(&peer),
            db.0.clone(),
        )
        .await
        .expect("the router builds");
        Self {
            base: serve(app).await,
            welt,
            http: reqwest::Client::new(),
            // The month that is over is always inside a submission window.
            period: netzbilanzd::mabis::sync_engine::previous_month_period(mako_fristen::heute()),
            db,
        }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let resp = self
            .http
            .post(format!("{}/api/v1/mabis/{path}", self.base))
            .json(&body)
            .send()
            .await
            .expect("answered");
        (
            resp.status().as_u16(),
            resp.json().await.unwrap_or_default(),
        )
    }

    async fn get(&self, path: &str) -> Value {
        self.http
            .get(format!("{}/api/v1/mabis/{path}", self.base))
            .send()
            .await
            .expect("answered")
            .json()
            .await
            .expect("JSON")
    }

    /// The newest run once it has an outcome, with its series.
    async fn ergebnis(&self, runs: usize) -> Value {
        for _ in 0..200 {
            let list = self.get("runs").await;
            let rows = list["runs"].as_array().expect("runs");
            if rows.len() == runs && rows[0]["status"] != "pending" {
                let id = rows[0]["id"].as_str().unwrap();
                return self.get(&format!("runs/{id}")).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("run {runs} has no outcome");
    }

    /// File the month and answer the run.
    async fn einreichen(&self) -> Value {
        let (status, body) = self.post("sync", json!({})).await;
        assert_eq!(status, 202, "{body}");
        self.ergebnis(1).await
    }

    /// The version is a second-precision instant, so the next one needs the
    /// next second.
    async fn naechste_version(&self) {
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }

    fn eingereicht(&self) -> Vec<Value> {
        self.welt.lock().unwrap().eingereicht.clone()
    }

    /// `(Zählpunkt, OBIS, kWh of each quarter-hour, quarter-hours)` per filed
    /// message, by Zählpunkt.
    fn reihen(&self) -> Vec<(String, String, BTreeSet<Decimal>, usize)> {
        let mut out: Vec<_> = self
            .eingereicht()
            .iter()
            .map(|p| {
                let slots = p["intervals"].as_array().unwrap();
                (
                    p["mabis_zp_id"].as_str().unwrap().to_owned(),
                    p["obis_code"].as_str().unwrap().to_owned(),
                    slots
                        .iter()
                        .map(|s| s["quantity_kwh"].as_str().unwrap().parse().unwrap())
                        .collect(),
                    slots.len(),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn slots(&self) -> usize {
        let (from, to) =
            netzbilanzd::mabis::sync_engine::aggregation_window(self.period.0, self.period.1);
        usize::try_from((to - from).whole_minutes() / 15).unwrap()
    }
}

fn kwh(n: i64) -> BTreeSet<Decimal> {
    BTreeSet::from([Decimal::from(n)])
}

/// Two Bilanzkreise in one Bilanzierungsgebiet are two series, each with its
/// own Marktlokationen and under its own Zählpunkt. One series over both bills
/// each BKV for the other's customers.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn two_bilanzkreise_in_one_gebiet_are_two_series() {
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    let obis = "1-1:1.29.0".to_owned();
    assert_eq!(
        a.reihen(),
        [
            (ZP_A.to_owned(), obis.clone(), kwh(2), a.slots()),
            (ZP_B.to_owned(), obis, kwh(5), a.slots()),
        ]
    );
    // DTM+492 names the month filed, not the UTC month its first instant is in.
    let monat = format!(
        "{:04}{:02}",
        a.period.0.year(),
        u8::from(a.period.0.month())
    );
    for p in a.eingereicht() {
        assert_eq!(p["series"], "Z97", "BK-SZR (Kategorie A)");
        assert_eq!(p["balancing_period"], monat);
    }
    let kreise: Vec<&Value> = run["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["bilanzkreis_id"])
        .collect();
    assert_eq!(kreise, [KREIS_A, KREIS_B]);
    assert_eq!(run["nicht_enthalten"], json!(["DBA", "VZR"]));
}

/// Lastgangsumme and Einspeisegangsumme of one Bilanzkreis are two series with
/// their own OBIS-Kennzahl: summed into one, the feed-in reads as consumption.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_zeitreihentyp_splits_the_series() {
    let mut w = Welt::default();
    w.malo(MALO_1, KREIS_A, "LGS", Decimal::from(2));
    w.malo(MALO_3, KREIS_A, "EGS", Decimal::from(7));
    w.zaehlpunkt(KREIS_A, "LGS", ZP_A);
    w.zaehlpunkt(KREIS_A, "EGS", ZP_A_EGS);
    let a = Aufbau::neu(w).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    assert_eq!(
        a.reihen(),
        [
            (ZP_A.to_owned(), "1-1:1.29.0".to_owned(), kwh(2), a.slots()),
            (
                ZP_A_EGS.to_owned(),
                "1-1:2.29.0".to_owned(),
                kwh(7),
                a.slots()
            ),
        ]
    );
}

/// A Marktlokation the ÜNB aggregates is in none of the Netzbetreiber's series
/// and is counted (Kap. 3.9.1.1). Filed by both, its energy settles twice;
/// treated as a defect, no Netzbetreiber that has one could file.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_malo_the_uenb_aggregates_is_left_out_and_counted() {
    let mut w = zwei_bilanzkreise();
    w.malo(MALO_3, KREIS_A, "LGS", Decimal::from(100))["aggregationszustaendigkeit"] =
        "UEBERTRAGUNGSNETZBETREIBER".into();
    let a = Aufbau::neu(w).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    assert_eq!(run["uenb_malo_count"], 1);
    assert_eq!(run["malo_count"], 2);
    assert_eq!(a.reihen()[0].2, kwh(2), "none of the ÜNB's 100 kWh");
    assert!(!a.welt.lock().unwrap().gelesen.contains(MALO_3));
}

/// A run that cannot place every Marktlokation files nothing and names the one
/// in the way: each of these files a series that is short or credited to the
/// wrong Bilanzkreis, and the BIKO accepts it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn what_cannot_be_placed_refuses_the_run_by_name() {
    type Defekt = fn(&mut Welt);
    let faelle: [(&str, &str, Defekt); 5] = [
        ("an unknown Bilanzkreis", MALO_2, |w| {
            w.bilanzierungen[1]["bilanzkreis"] = Value::Null;
        }),
        ("readings without a Bilanzierung", MALO_2, |w| {
            w.bilanzierungen.remove(1);
        }),
        ("a missing quarter-hour", MALO_2, |w| {
            w.luecke.insert(MALO_2.to_owned(), 17);
        }),
        ("a Bilanzierung without readings", MALO_2, |w| {
            w.lastgang.remove(&(MALO_2.to_owned(), "BEZUG"));
        }),
        ("a combination without a Zählpunkt", KREIS_B, |w| {
            w.zaehlpunkte.remove(1);
        }),
    ];
    for (fall, nennt, defekt) in faelle {
        let mut w = zwei_bilanzkreise();
        defekt(&mut w);
        let a = Aufbau::neu(w).await;
        let run = a.einreichen().await;
        assert_eq!(run["status"], "failed", "{fall}: {run}");
        assert!(
            run["error_msg"].as_str().unwrap().contains(nennt),
            "{fall}: {run}"
        );
        assert!(a.eingereicht().is_empty(), "{fall}: nothing is filed");
    }
}

/// A Bilanzkreis change on the 11th puts the first ten days into the old
/// Bilanzkreis and the rest into the new one, and each series still covers the
/// whole month (Kap. 3.8.1).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_bilanzkreis_change_inside_the_month_splits_the_energy() {
    let (from, _) = netzbilanzd::mabis::sync_engine::previous_month_period(mako_fristen::heute());
    let wechsel = mako_fristen::berlin_midnight(from.replace_day(11).unwrap());
    let wechsel_text = wechsel.format(&Rfc3339).unwrap();
    let mut w = Welt::default();
    w.malo(MALO_1, KREIS_A, "LGS", Decimal::from(2))["bilanzierungsende"] =
        wechsel_text.clone().into();
    w.malo(MALO_1, KREIS_B, "LGS", Decimal::from(2))["bilanzierungsbeginn"] = wechsel_text.into();
    w.zaehlpunkt(KREIS_A, "LGS", ZP_A);
    w.zaehlpunkt(KREIS_B, "LGS", ZP_B);
    let a = Aufbau::neu(w).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    assert_eq!(run["malo_count"], 1);

    let vorher =
        usize::try_from((wechsel - mako_fristen::berlin_midnight(from)).whole_minutes() / 15)
            .unwrap();
    for p in a.eingereicht() {
        let slots: Vec<&str> = p["intervals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["quantity_kwh"].as_str().unwrap())
            .collect();
        assert_eq!(slots.len(), a.slots());
        let belegt = |s: &[&str]| {
            s.iter()
                .all(|q| q.parse::<Decimal>() == Ok(Decimal::from(2)))
        };
        let leer = |s: &[&str]| s.iter().all(|q| q.parse::<Decimal>() == Ok(Decimal::ZERO));
        let (alt, neu) = slots.split_at(vorher);
        if p["mabis_zp_id"] == ZP_A {
            assert!(belegt(alt) && leer(neu));
        } else {
            assert!(leer(alt) && belegt(neu));
        }
    }
}

/// An active Zählpunkt without a Marktlokation still gets its series, of zeros
/// (Kap. 3.8.1): the BIKO waits for one as long as the Zählpunkt is active.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_active_zaehlpunkt_without_malos_gets_a_zero_series() {
    let mut w = zwei_bilanzkreise();
    w.zaehlpunkt(KREIS_A, "EGS", ZP_A_EGS);
    let a = Aufbau::neu(w).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    let leer = &a.reihen()[2];
    assert_eq!(
        (leer.0.as_str(), &leer.2, leer.3),
        (ZP_A_EGS, &kwh(0), a.slots())
    );
}

/// A retry files the Bilanzkreis that did not reach the BIKO and not the one
/// that did: an acked Summenzeitreihe cannot be withdrawn.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_retry_files_only_the_series_that_failed() {
    let mut w = zwei_bilanzkreise();
    w.gestoert.insert(ZP_B.to_owned());
    let a = Aufbau::neu(w).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run["error_msg"].as_str().unwrap().contains(KREIS_B));
    assert_eq!(a.eingereicht().len(), 1);

    a.welt.lock().unwrap().gestoert.clear();
    a.naechste_version().await;
    let status = a
        .http
        .put(format!(
            "{}/api/v1/mabis/runs/{}/retry",
            a.base,
            run["id"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status.as_u16(), 202);
    let retry = a.ergebnis(2).await;
    assert_eq!(retry["status"], "acked", "{retry}");
    let filed = a.eingereicht();
    assert_eq!(filed.len(), 2);
    assert_eq!(filed[1]["mabis_zp_id"], ZP_B);
}

/// A negative Prüfmitteilung to one Bilanzkreis is answered by a new version of
/// that series alone (Kap. 10.10.2). A new version of the other starts as
/// Prüfdaten and settles only after its BKV agrees a second time — for a series
/// nobody objected to.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_negative_pruefmitteilung_corrects_only_its_series() {
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let run = a.einreichen().await;
    assert_eq!(run["status"], "acked", "{run}");
    let correction = json!({ "corrects_run_id": run["id"] });

    let (status, body) = a.post("sync", correction.clone()).await;
    assert_eq!(status, 409, "nobody objected yet: {body}");

    let answer = |version: &Value, zp: &str| {
        json!({
            "mabis_zp_id": zp, "version": version,
            "period_from": a.period.0, "period_to": a.period.1,
        })
    };
    let mit = |mut v: Value, extra: Value| {
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    let negativ = json!({ "positiv": false, "sender_mp_id": "9900077000006", "pid": 21003 });
    let (status, _) = a
        .post(
            "pruefmitteilung",
            mit(
                answer(&json!("2020-01-01T00:00:00Z"), ZP_B),
                negativ.clone(),
            ),
        )
        .await;
    assert_eq!(status, 404, "a version that was never filed");
    let (status, body) = a
        .post(
            "pruefmitteilung",
            mit(answer(&run["version"], ZP_B), negativ),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let (status, body) = a
        .post(
            "datenstatus",
            mit(
                answer(&run["version"], ZP_A),
                json!({ "datenstatus": "Prüfdaten" }),
            ),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    let offen = a.get("korrekturbedarf").await;
    assert_eq!(offen["count"], 1);
    assert_eq!(offen["korrekturbedarf"][0]["bilanzkreis_id"], KREIS_B);
    assert_eq!(offen["korrekturbedarf"][0]["zeitreihentyp"], "LGS");
    let gelesen = a
        .get(&format!("runs/{}", run["id"].as_str().unwrap()))
        .await;
    let datenstatus: Vec<&Value> = gelesen["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["datenstatus"])
        .collect();
    assert_eq!(
        datenstatus,
        [&json!("PRUEFDATEN"), &Value::Null],
        "the Datenstatus belongs to the series it names"
    );

    a.naechste_version().await;
    let (status, body) = a.post("sync", correction.clone()).await;
    assert_eq!(status, 202, "{body}");
    let korrektur = a.ergebnis(2).await;
    assert_eq!(korrektur["status"], "acked", "{korrektur}");
    let filed = a.eingereicht();
    assert_eq!(filed.len(), 3, "one new version, of one series");
    assert_eq!(filed[2]["mabis_zp_id"], ZP_B);
    let version = |p: &Value| p["version"].as_str().unwrap().to_owned();
    assert!(version(&filed[2]) > version(&filed[0]), "ascending");
    assert_eq!(a.get("korrekturbedarf").await["count"], 0);
    let (status, _) = a.post("sync", correction).await;
    assert_eq!(status, 409, "the objection is answered");
}

/// The Netzbetreiber may send a further version without an objection
/// (Kap. 10.9.2) and then names the series.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_on_own_initiative_files_the_named_series() {
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let run = a.einreichen().await;
    let fremd = json!({ "corrects_run_id": run["id"], "series_ids": [run["id"]] });
    assert_eq!(
        a.post("sync", fremd).await.0,
        422,
        "not a series of the run"
    );

    a.naechste_version().await;
    let series = &run["series"][0];
    let (status, body) = a
        .post(
            "sync",
            json!({ "corrects_run_id": run["id"], "series_ids": [series["id"]] }),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(a.ergebnis(2).await["status"], "acked");
    let filed = a.eingereicht();
    assert_eq!(filed.len(), 3);
    assert_eq!(filed[2]["mabis_zp_id"], series["mabis_zp_id"]);
}

/// Two runs of one month at once read the same list of what is filed and file
/// the same binding series twice.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_month_has_one_run_at_a_time() {
    use netzbilanzd::mabis::pg::Monatssperre;
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let (from, to) = a.period;
    let tenant = crate::router_builds::mabis_config("http://x").tenant;
    let nehmen = || Monatssperre::nehmen(&a.db.0, &tenant, from, to);
    let sperre = nehmen().await.unwrap().expect("the month is free");
    assert!(nehmen().await.unwrap().is_none());
    let (status, body) = a.post("sync", json!({})).await;
    assert_eq!((status, &body["code"]), (409, &"run_under_way".into()));

    sperre.freigeben().await;
    a.naechste_version().await;
    assert_eq!(a.einreichen().await["status"], "acked");
    let (status, body) = a.post("sync", json!({})).await;
    assert_eq!((status, &body["code"]), (409, &"month_filed".into()));
}

/// A process that dies mid-run leaves a `pending` row nobody works on. The next
/// run of the month closes it and files; a month held by a dead run is never
/// filed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_run_whose_process_died_does_not_hold_the_month() {
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let tot: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO submission_runs
             (period_from, period_to, version, sender_mp_id, receiver_mp_id, tenant, triggered_at)
         VALUES ($1, $2, date_trunc('second', now()) - interval '1 hour', 'x', 'y', $3,
                 now() - interval '1 hour')
         RETURNING id",
    )
    .bind(a.period.0)
    .bind(a.period.1)
    .bind(crate::router_builds::mabis_config("http://x").tenant)
    .fetch_one(&a.db.0)
    .await
    .unwrap();
    let (status, body) = a.post("sync", json!({})).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(a.ergebnis(2).await["status"], "acked");
    let tot = a.get(&format!("runs/{tot}")).await;
    assert_eq!(tot["status"], "failed", "{tot}");
    assert_eq!(tot["attempt_count"], 1, "{tot}");
}

/// The BIKO assigns the KBKA statuses in the KBKA alone. One named for a series
/// of the BKA is the sender's mistake, and the refusal says so.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_datenstatus_of_the_other_lauf_is_refused() {
    let a = Aufbau::neu(zwei_bilanzkreise()).await;
    let run = a.einreichen().await;
    let status = |s: &str| {
        json!({
            "mabis_zp_id": ZP_A, "period_from": run["period_from"], "period_to": run["period_to"],
            "version": run["version"], "datenstatus": s,
        })
    };
    let (code, body) = a.post("datenstatus", status("Abrechnungsdaten KBKA")).await;
    assert_eq!(
        (code, &body["code"]),
        (422, &"datenstatus_of_the_other_lauf".into()),
        "{body}"
    );
    let (code, body) = a.post("datenstatus", status("Abrechnungsdaten")).await;
    assert_eq!(code, 200, "{body}");
}
