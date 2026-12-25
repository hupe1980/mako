//! The counterparty's Antwortcode reaches the read model with the list it
//! named, against real PostgreSQL.
//!
//! makod states the code of an answered Lieferbeginn on the
//! `de.mako.engine.process.completed` it emits (`data.antwortcode`,
//! `data.codeliste`). Without it a refused Anmeldung is a `completed` row and
//! nothing else: the reason the Netzbetreiber gave is on the wire and in
//! makod's Verlauf, and on no read of the process.

use mako_test_support::postgres::{Database, postgres};
use std::collections::HashSet;
use std::sync::Arc;

use processd::obs::project::{ObsState, project};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::datetime;
use uuid::Uuid;

pub(super) async fn pg_pool() -> Database {
    let (pool, container) = postgres(4).await;
    processd::pg::MIGRATOR
        .run(&pool)
        .await
        .expect("apply processd schema");
    (pool, container)
}

const TENANT: &str = "9900357000004";

fn state(pool: &sqlx::PgPool) -> ObsState {
    ObsState {
        repo: processd::obs::pg::PgProcessProjectionRepository::new(pool.clone()),
        tenant: TENANT.to_owned(),
        verbundene_lieferanten: Arc::new(HashSet::new()),
    }
}

fn event(
    ce_type: &str,
    process: Uuid,
    pid: u32,
    at: OffsetDateTime,
    data: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "specversion": "1.0",
        "id": Uuid::new_v4().to_string(),
        "source": mako_service::source("marktd",mako_service::oidc::demo::TENANT),
        "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
        "type": ce_type,
        "subject": process.to_string(),
        "time": at.format(&Rfc3339).expect("rfc3339"),
        "makopid": pid,
        "makoworkflow": "gpke-lf-anmeldung",
        "data": data,
    })
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_anmeldung_keeps_the_code_the_netzbetreiber_sent() {
    let (pool, _pg) = pg_pool().await;
    let obs = state(&pool);
    let process = Uuid::new_v4();
    let t0 = datetime!(2026-11-02 09:00 UTC);

    project(
        &obs,
        &event(
            mako_events::mako::PROCESS_INITIATED,
            process,
            55_001,
            t0,
            serde_json::json!({ "malo_id": "51238696012" }),
        ),
    )
    .await
    .expect("initiated");
    let open = obs.repo.get(process, TENANT).await.unwrap().expect("row");
    assert_eq!(open.antwort_code, None, "no answer yet");

    project(
        &obs,
        &event(
            mako_events::mako::PROCESS_COMPLETED,
            process,
            55_003,
            t0 + time::Duration::hours(1),
            serde_json::json!({
                "pid": 55_003,
                "malo_id": "51238696012",
                "accepted": false,
                "outcome": "rejected",
                "antwortcode": "A02",
                "codeliste": "E_0622",
            }),
        ),
    )
    .await
    .expect("completed");

    let answered = obs.repo.get(process, TENANT).await.unwrap().expect("row");
    assert_eq!(
        answered.state,
        processd::obs::domain::ProcessState::Rejected,
        "an Ablehnung completes the process without doing what it set out to do"
    );
    assert_eq!(answered.antwort_code.as_deref(), Some("A02"));
    assert_eq!(answered.antwort_codeliste.as_deref(), Some("E_0622"));
    assert_eq!(
        answered.erc_code, None,
        "an answer is not an APERAK refusal"
    );
    assert_eq!(
        answered.bedeutung(),
        mako_pruefung::codes::lookup("E_0622", "A02").map(|c| c.bedeutung)
    );
    assert!(answered.bedeutung().is_some());

    // A redelivered APERAK after the answer carries no code: the answer stays.
    project(
        &obs,
        &event(
            mako_events::mako::APERAK_ACCEPTED,
            process,
            55_001,
            t0 + time::Duration::hours(2),
            serde_json::json!({}),
        ),
    )
    .await
    .expect("aperak");
    let kept = obs.repo.get(process, TENANT).await.unwrap().expect("row");
    assert_eq!(kept.antwort_code.as_deref(), Some("A02"));
    assert_eq!(kept.antwort_codeliste.as_deref(), Some("E_0622"));
}

/// A code without a list replaces the earlier pair whole: the old list never
/// stands beside the new code and words it from the wrong tree.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_later_code_replaces_the_pair_and_never_borrows_the_earlier_list() {
    let (pool, _pg) = pg_pool().await;
    let obs = state(&pool);
    let process = Uuid::new_v4();
    let t0 = datetime!(2026-11-02 09:00 UTC);
    for (n, data) in [
        serde_json::json!({ "antwortcode": "A02", "codeliste": "E_0622" }),
        serde_json::json!({ "antwortcode": "A07" }),
    ]
    .into_iter()
    .enumerate()
    {
        project(
            &obs,
            &event(
                mako_events::mako::PROCESS_COMPLETED,
                process,
                55_003,
                t0 + time::Duration::minutes(i64::try_from(n).unwrap()),
                data,
            ),
        )
        .await
        .expect("completed");
    }
    let row = obs.repo.get(process, TENANT).await.unwrap().expect("row");
    assert_eq!(row.antwort_code.as_deref(), Some("A07"));
    assert_eq!(row.antwort_codeliste, None);
    assert_eq!(row.bedeutung(), None, "no list, no wording");
}

/// The payload makod's `gpke-lf-anmeldung` builds for a 55003 is the payload
/// this read model takes the code from: built by the real workflow, not by
/// hand, so a key renamed on one side fails here.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_code_the_workflow_states_is_the_code_the_read_model_keeps() {
    use mako_engine::envelope::Antwortcode;
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::lf_anmeldung::{
        GpkeLfAnmeldungWorkflow, LfAnmeldungCommand, LfAnmeldungEvent, LfAnmeldungState,
    };

    let (pool, _pg) = pg_pool().await;
    let pending = GpkeLfAnmeldungWorkflow::apply(
        LfAnmeldungState::New,
        &LfAnmeldungEvent::Initiated {
            pruefidentifikator: Pruefidentifikator::new(55_001).unwrap(),
            vorgangsnummer: "T-1".to_owned(),
            location_id: MaLo::new("51238696012"),
            sender: MarktpartnerCode::new("9900000000001"),
            receiver: MarktpartnerCode::new("9900000000002"),
            process_date: "2026-12-01".to_owned(),
        },
    );
    let out = GpkeLfAnmeldungWorkflow::handle(
        &pending,
        LfAnmeldungCommand::HandleAntwort {
            response_pid: Pruefidentifikator::new(55_003).unwrap(),
            accepted: false,
            reason: None,
            response_ref: MessageRef::new("NB-RESP-001"),
            antwort: Some(Antwortcode::new("A02", Some("E_0622"))),
        },
    )
    .expect("the 55003 is handled");
    let completed = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "ProcessCompleted")
        .expect("a ProcessCompleted for the ERP outbox");

    let obs = state(&pool);
    let process = Uuid::new_v4();
    project(
        &obs,
        &event(
            mako_events::mako::PROCESS_COMPLETED,
            process,
            55_003,
            datetime!(2026-11-02 10:00 UTC),
            completed.payload.clone(),
        ),
    )
    .await
    .expect("completed");
    let row = obs.repo.get(process, TENANT).await.unwrap().expect("row");
    assert_eq!(row.antwort_code.as_deref(), Some("A02"));
    assert_eq!(row.antwort_codeliste.as_deref(), Some("E_0622"));
    assert!(row.bedeutung().is_some());
    assert_eq!(
        row.state,
        processd::obs::domain::ProcessState::Rejected,
        "the verdict the workflow states is the state the read model keeps"
    );
}

/// Project the `ProcessCompleted` a workflow queued, as makod's ERP worker
/// delivers it, and read the row back.
async fn project_completion(
    pool: &sqlx::PgPool,
    workflow: &str,
    pid: u32,
    payload: serde_json::Value,
) -> processd::obs::domain::ProcessProjection {
    let obs = state(pool);
    let process = Uuid::new_v4();
    let mut ce = event(
        mako_events::mako::PROCESS_COMPLETED,
        process,
        pid,
        datetime!(2026-11-02 10:00 UTC),
        payload,
    );
    ce["makoworkflow"] = serde_json::json!(workflow);
    project(&obs, &ce).await.expect("completed");
    obs.repo.get(process, TENANT).await.unwrap().expect("row")
}

/// The MSBA's ORDRSP 19016 refusing a Gerätewechselabsicht with `E17` ends
/// the process, and its code reaches the read model with the Codeliste the
/// ORDRSP names — worded by the BDEW, not by a code alone.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_wim_19016_e17_reaches_the_read_model_with_its_wording() {
    use mako_engine::types::{DeviceId, MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_wim::geraeteubernahme::{
        GeraeteubernahmeCommand, GeraeteubernahmeState, WimGeraeteubernahmeWorkflow,
    };

    let (pool, _pg) = pg_pool().await;
    // Anzeige on Mon 2026-03-02 for Wed 2026-03-04 — inside the
    // Mindestvorlaufzeit, so the 19016 `E17` goes out at once.
    let out = WimGeraeteubernahmeWorkflow::handle(
        &GeraeteubernahmeState::default(),
        GeraeteubernahmeCommand::ReceiveOrders {
            content_digest: "test-order".into(),
            pid: Pruefidentifikator::new(17_009).unwrap(),
            sender: MarktpartnerCode::new("9900000000001"),
            receiver: MarktpartnerCode::new(TENANT),
            bezug: mako_wim::geraeteubernahme::Bestellbezug::Wechsel {
                melo_id: Some(MeLo::new("DE0000000001234567890000000000001")),
                geraetenummern: vec![DeviceId::new("1ESY1161234567")],
            },
            document_date: Some("202611090900".into()),
            termin: Some("20260304".to_owned()),
            message_ref: MessageRef::new("ORD-1"),
            orders_nummer: "ORD-DOC-1".to_owned(),
            validation_passed: true,
            validation_errors: vec![],
            sparte: mako_engine::types::Sparte::Strom,
            received_at: datetime!(2026-03-02 09:00 UTC),
        },
    )
    .expect("the 17009 is answered");
    let completed = out
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "ProcessCompleted")
        .expect("the refusal queues its completion");
    let row = project_completion(
        &pool,
        "wim-geraeteubernahme",
        19_016,
        completed.payload.clone(),
    )
    .await;
    assert_eq!(row.antwort_code.as_deref(), Some("E17"));
    assert_eq!(row.antwort_codeliste.as_deref(), Some("S_0066"));
    assert_eq!(
        row.bedeutung(),
        mako_pruefung::codes::lies("S_0066", "E17").map(|c| c.bedeutung)
    );
    assert!(row.bedeutung().is_some());
    assert_eq!(row.state, processd::obs::domain::ProcessState::Rejected);
}

/// The NB's own Ablehnung 55003 states its code too: the reason it gave
/// reaches its own read model, not only the LF's.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_nbs_55003_reaches_the_read_model_with_its_wording() {
    use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_gpke::{
        GpkeSupplierChangeWorkflow as W, LfAntwort, SupplierChangeCommand, SupplierChangeState,
    };

    let (pool, _pg) = pg_pool().await;
    let received = W::handle(
        &SupplierChangeState::default(),
        SupplierChangeCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::new(55_001).unwrap(),
            sender: MarktpartnerCode::new("9911111111111"),
            receiver: MarktpartnerCode::new(TENANT),
            location_id: MaLo::new("51238696012"),
            document_date: "20261020".to_owned(),
            fixed_term: None,
            process_date: "20261201".to_owned(),
            bilanzierungsgebiet: None,
            bilanzkreis: None,
            bilanzierungsmethode: None,
            fallgruppe: None,
            transaktionsgrund: Some("E01".to_owned()),
            transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
            veraeusserungsform: None,
            tranchengroesse_prozent: None,
            vorgangsnummer: None,
            produktpaket_id: Some("1".to_owned()),
            kunde_name: None,
            kunde_namensformat: None,
            message_ref: MessageRef::new("ANM-1"),
            validation_passed: true,
            validation_errors: vec![],
        },
    )
    .expect("the 55001 is received");
    let pending = received
        .events
        .iter()
        .fold(SupplierChangeState::default(), W::apply);
    let answered = W::handle(
        &pending,
        SupplierChangeCommand::SendAntwort {
            antwort: LfAntwort::ablehnung("A02", "E_0622"),
            obligations: vec![],
            displacements: None,
            lfa_lieferende: None,
        },
    )
    .expect("the 55003 is queued");
    let completed = answered
        .outbox
        .iter()
        .find(|o| o.message_type.as_ref() == "ProcessCompleted")
        .expect("the 55003 queues its completion");
    let row = project_completion(
        &pool,
        "gpke-supplier-change",
        55_003,
        completed.payload.clone(),
    )
    .await;
    assert_eq!(row.antwort_code.as_deref(), Some("A02"));
    assert_eq!(row.antwort_codeliste.as_deref(), Some("E_0622"));
    assert!(row.bedeutung().is_some());
    assert_eq!(row.state, processd::obs::domain::ProcessState::Rejected);
}

fn signed_delivery(ce: &serde_json::Value) -> axum::http::Request<axum::body::Body> {
    let cfg: toml::Value =
        toml::from_str(include_str!("../../../../../deploy/demo/processd.toml")).unwrap();
    let body = serde_json::to_vec(ce).unwrap();
    let mut request = axum::http::Request::post("/webhook")
        .header("content-type", "application/cloudevents+json");
    for (name, value) in mako_service::webhook::configured_headers(
        cfg["webhook"]["inbound_secret"].as_str().unwrap(),
        ce["id"].as_str().unwrap(),
        time::OffsetDateTime::now_utc().unix_timestamp(),
        &body,
    )
    .unwrap()
    {
        request = request.header(name, value);
    }
    request.body(axum::body::Body::from(body)).unwrap()
}

async fn deliver(app: &axum::Router, ce: &serde_json::Value) {
    use tower::ServiceExt as _;
    let request = signed_delivery(ce);
    let response = app.clone().oneshot(request).await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());
}

async fn mcp_read(
    endpoint: &mako_service::mcp::conformance::Endpoint,
    token: &str,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let answer = endpoint
        .post(
            &[
                ("MCP-Protocol-Version", "2025-11-25"),
                ("Authorization", &format!("Bearer {token}")),
            ],
            &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
          "params":{"name":tool,"arguments":arguments}}),
        )
        .await;
    answer.message["result"]["structuredContent"]
        .as_object()
        .unwrap_or_else(|| panic!("{}: {}", tool, answer.body))
        .clone()
        .into()
}

pub(super) fn announcement(
    own: &str,
    outgoing: bool,
    process: Uuid,
    at: OffsetDateTime,
) -> serde_json::Value {
    use mako_engine::types::{MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
    use mako_engine::workflow::Workflow as _;
    use mako_wim::{
        ersteinbau::{
            ErsteinbauCommand, ErsteinbauState, Informationsempfaenger, WimErsteinbauWorkflow,
        },
        geraetewechsel::IftstaReferenz,
    };
    let own_party = MarktpartnerCode::new("9900357000035");
    let peer = MarktpartnerCode::new("9900000000003");
    let melo_id = MeLo::new("DE0000000001234567890000000000001");
    let umstellungszeitpunkt = time::macros::date!(2026 - 12 - 01);
    let message_ref = MessageRef::new("MSG-21029");
    let command = if outgoing {
        ErsteinbauCommand::SendVorabinformation {
            short_notice: None,
            sent_on: time::macros::date!(2026 - 01 - 01),
            gmsb: own_party,
            wmsb: peer,
            melo_id,
            umstellungszeitpunkt,
            message_ref,
        }
    } else {
        ErsteinbauCommand::ReceiveVorabinformation {
            pid: Pruefidentifikator::new(21_029).unwrap(),
            gmsb: peer,
            empfaenger: own_party,
            information_an: match own {
                "LF" => Some(Informationsempfaenger::Lieferant {
                    malo: mako_engine::types::MaLo::new("51238696012"),
                    preisreferenz: mako_engine::types::Preisreferenz::Preisschluesselstamm(
                        "P1".into(),
                    ),
                }),
                "NB" => Some(Informationsempfaenger::Netzbetreiber),
                "MSB" => None,
                other => panic!("unsupported recipient {other}"),
            },
            melo_id,
            umstellungszeitpunkt,
            message_ref,
            validation_passed: true,
            validation_errors: vec![],
            referenz: IftstaReferenz {
                dokumentennummer: "IFT-21029".into(),
                vorgangsnummer: "1".into(),
            },
        }
    };
    let output = WimErsteinbauWorkflow::handle(&ErsteinbauState::New, command).unwrap();
    let (kind, notification) = output
        .outbox
        .iter()
        .find_map(|out| match out.message_type.as_ref() {
            "ProcessInitiated" => Some((mako_events::mako::PROCESS_INITIATED, out)),
            "ProcessCompleted" => Some((mako_events::mako::PROCESS_COMPLETED, out)),
            _ => None,
        })
        .expect("the workflow projects this leg");
    let mut ce = event(kind, process, 21_029, at, notification.payload.clone());
    let data = ce["data"].as_object_mut().unwrap();
    let document = data.remove("vorabinformation_ref").unwrap();
    let transaction = data.remove("vorgangsnummer").unwrap();
    let (from, to, direction) = if outgoing {
        ("own_mp_id", "partner_mp_id", "outbound")
    } else {
        ("partner_mp_id", "own_mp_id", "inbound")
    };
    ce["data"]["market_reference"] = serde_json::json!({
        "document":document,"transaction":transaction,
        "sender":{"id":data[from],"role":"MSB"},
        "receiver":{"id":data[to],"role":own},
        "direction":direction,"pruefidentifikator":"21029"
    });
    ce["makoworkflow"] = mako_wim::ersteinbau::WORKFLOW_NAME.into();
    ce["marktrole"] = own.into();
    ce
}

/// WiM Strom Teil 1 Kap. 3.5.2 Nr. 1–4, pp. 61–64 assigns the answer to the wMSB alone.
#[tokio::test]
#[ignore = "needs Docker — just test-processd-db"]
async fn db_scenarios_ersteinbau_distinguishes_both_sides_notices_and_unknown_context() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use mako_service::oidc::demo;
    use tower::ServiceExt as _;

    let (pool, _pg) = pg_pool().await;
    let cfg: processd::config::Config =
        toml::from_str(include_str!("../../../../../deploy/demo/processd.toml")).unwrap();
    let tenant = cfg.identity.tenant.clone();
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool.clone())
        .await
        .unwrap();
    let endpoint = mako_service::mcp::conformance::Endpoint::serve(app.clone(), "/mcp").await;
    let receipt = datetime!(2026-07-07 21:59 UTC);
    let token = demo::mint(demo::persona("admin").unwrap());
    let peer = "9900000000003";
    for (own, context, expected) in [
        ("MSB", "owed", "owed"),
        ("MSB", "expected", "expected"),
        ("LF", "informational", "informational"),
        ("NB", "informational", "informational"),
        ("LF", "missing", "unresolved"),
        ("LF", "contradictory", "unresolved"),
    ] {
        let process = Uuid::new_v4();
        let mut ce = announcement(own, context == "expected", process, receipt);
        if expected == "unresolved" {
            ce["data"]
                .as_object_mut()
                .unwrap()
                .remove("market_reference");
        }
        match context {
            "missing" => {
                ce["data"].as_object_mut().unwrap().remove("answer_context");
            }
            "contradictory" => ce["data"]["answer_context"] = "owed".into(),
            _ => {}
        }
        for _ in 0..2 {
            deliver(&app, &ce).await;
        }
        let row = state(&pool)
            .repo
            .get(process, &tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(&row).unwrap()["answer_context"],
            expected,
            "{own} {context}"
        );
        let request = Request::get(format!("/obs/processes/{process}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        let rest: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 32_768).await.unwrap()).unwrap();
        let mcp = mcp_read(
            &endpoint,
            &token,
            "get_process",
            serde_json::json!({"process_id":process}),
        )
        .await;
        assert_eq!(mcp["answer_context"], expected);
        assert_eq!(rest["answer_context"], expected);
        assert_eq!(rest["deadline_at"], mcp["deadline_at"]);
        assert_eq!(row.deadline_at.is_some(), expected == "owed");
        let open = mcp_read(
            &endpoint,
            &token,
            "list_open_processes",
            serde_json::json!({"pids":[21_029]}),
        )
        .await;
        let on_list = open["prozesse"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["process_id"] == process.to_string());
        assert_eq!(
            on_list.map(|entry| entry["answer_context"].as_str().unwrap()),
            matches!(expected, "owed" | "expected").then_some(expected)
        );
        let record = mcp_read(
            &endpoint,
            &token,
            "get_counterparty_record",
            serde_json::json!({
            "mp_id":peer,"rolle":"MSB","von":"2026-07-07","bis":"2026-07-07"}),
        )
        .await;
        let record_entry = record["prozesse"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["process_id"] == process.to_string());
        assert!(record_entry.is_none_or(|entry| entry["beantwortet_um"].is_null()));
        let category = record_entry.and_then(|entry| entry["kategorie"].as_str());
        assert_eq!(
            category,
            match expected {
                "owed" => None,
                "expected" => Some("eingang_unbestaetigt"),
                "informational" => Some("ohne_frist"),
                _ => Some("schuldner_unbestimmt"),
            }
        );
        if expected != "owed" {
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM approval_queue WHERE process_id = $1")
                    .bind(process)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(count, 0);
        }
    }

    // A gMSB's A03 answers the request, while the later notice enqueue ends
    // the regular duty. Both arrival orders preserve those distinct instants.
    for completion_first in [false, true] {
        let process = Uuid::new_v4();
        let started = announcement("MSB", true, process, receipt);
        let mut answered = started.clone();
        answered["id"] = Uuid::new_v4().to_string().into();
        answered["type"] = mako_events::mako::PROCESS_ANSWERED.into();
        answered["time"] = "2026-07-08T07:00:00Z".into();
        answered["data"]["antwortcode"] = "A03".into();
        answered["data"]["codeliste"] = "E_0233".into();
        let mut finished = started.clone();
        finished["id"] = Uuid::new_v4().to_string().into();
        finished["type"] = mako_events::mako::PROCESS_COMPLETED.into();
        finished["time"] = "2026-07-09T07:00:00Z".into();
        deliver(&app, &started).await;
        if completion_first {
            deliver(&app, &finished).await;
        }
        deliver(&app, &answered).await;
        let row = state(&pool)
            .repo
            .get(process, &tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state.is_terminal(), completion_first);
        assert_eq!(row.answered_at, Some(datetime!(2026-07-08 07:00 UTC)));
        let view = mcp_read(
            &endpoint,
            &token,
            "get_process",
            serde_json::json!({"process_id": process}),
        )
        .await;
        assert_eq!(view["answered_at"], "2026-07-08T07:00:00Z");
        assert_eq!(
            view["state"],
            if completion_first {
                "completed"
            } else {
                "running"
            }
        );
        assert_eq!(row.antwort_code.as_deref(), Some("A03"));
        deliver(&app, &finished).await;
        deliver(&app, &answered).await;
        let row = state(&pool)
            .repo
            .get(process, &tenant)
            .await
            .unwrap()
            .unwrap();
        assert!(row.state.is_terminal());
        let record = mcp_read(
            &endpoint,
            &token,
            "get_counterparty_record",
            serde_json::json!({"mp_id":peer,"rolle":"MSB","von":"2026-07-07","bis":"2026-07-07"}),
        )
        .await;
        let entry = record["prozesse"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["process_id"] == process.to_string())
            .unwrap();
        assert_eq!(entry["beantwortet_um"], "2026-07-08T07:00:00Z");
        assert_eq!(entry["antwort_code"], "A03");
        assert_eq!(entry["kategorie"], "eingang_unbestaetigt");
    }

    // The local send and the market receipt have different Berlin dates.
    let process = Uuid::new_v4();
    let started = announcement("MSB", true, process, receipt);
    let mut delivered = started.clone();
    let physical = datetime!(2026-07-07 22:30 UTC);
    delivered["id"] = Uuid::new_v4().to_string().into();
    delivered["type"] = mako_events::mako::PROCESS_DELIVERED.into();
    delivered["time"] = "2026-07-07T22:30:00Z".into();
    for ce in [&delivered, &started, &delivered] {
        deliver(&app, ce).await;
    }
    let row = state(&pool)
        .repo
        .get(process, &tenant)
        .await
        .unwrap()
        .unwrap();
    let expected = mako_wim::ersteinbau::antwort_deadline(physical).unwrap();
    assert_eq!(
        row.deadline_at.unwrap().unix_timestamp(),
        expected.unix_timestamp()
    );
    assert!(row.answered_at.is_none());

    // A completion can be delivered before the initiation. Only the original
    // receipt dates the wMSB's window; replay cannot reopen the work item.
    let process = Uuid::new_v4();
    let initiation = announcement("MSB", false, process, receipt);
    let mut completion = initiation.clone();
    completion["id"] = Uuid::new_v4().to_string().into();
    completion["type"] = mako_events::mako::PROCESS_COMPLETED.into();
    completion["time"] = "2026-07-09T07:00:00Z".into();
    completion["data"]["antwortcode"] = "A03".into();
    completion["data"]["codeliste"] = "E_0233".into();
    deliver(&app, &completion).await;
    assert!(
        state(&pool)
            .repo
            .get(process, &tenant)
            .await
            .unwrap()
            .unwrap()
            .deadline_at
            .is_none()
    );
    for ce in [&initiation, &completion, &initiation] {
        deliver(&app, ce).await;
    }
    let row = state(&pool)
        .repo
        .get(process, &tenant)
        .await
        .unwrap()
        .unwrap();
    let expected = mako_fristen::antwort::antwort_deadline(21_029, receipt).unwrap();
    assert_eq!(
        row.deadline_at.unwrap().unix_timestamp_nanos() / 1_000,
        expected.unix_timestamp_nanos() / 1_000
    );
    assert_eq!(row.started_at, receipt);
    assert!(row.state.is_terminal());
    assert_eq!(row.antwort_code.as_deref(), Some("A03"));
    assert_eq!(row.partner_mp_id.as_deref(), Some(peer));

    let mut sparse = completion.clone();
    sparse["type"] = mako_events::mako::APERAK_ACCEPTED.into();
    sparse["data"] = serde_json::json!({});
    sparse["marktrole"] = serde_json::Value::Null;
    deliver(&app, &sparse).await;
    let replayed = state(&pool)
        .repo
        .get(process, &tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replayed.answer_context, row.answer_context);
    assert_eq!(replayed.mdm_role, row.mdm_role);
    assert_eq!(replayed.deadline_at, row.deadline_at);
    let mut missing_time = initiation.clone();
    missing_time["time"] = serde_json::Value::Null;
    let request = signed_delivery(&missing_time);
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        axum::http::StatusCode::BAD_REQUEST
    );
    let contradictory = announcement("MSB", true, process, receipt);
    let obs = ObsState {
        tenant: tenant.clone(),
        ..state(&pool)
    };
    assert!(matches!(
        project(&obs, &contradictory).await,
        Err(processd::obs::error::ObsError::ConflictingProjection(_))
    ));
    let request = signed_delivery(&contradictory);
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    let refusal: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(refusal["code"], "projection_context_conflict");
    let other_tenant = ObsState {
        tenant: "other-deployment".into(),
        ..obs.clone()
    };
    assert!(matches!(
        project(&other_tenant, &initiation).await,
        Err(processd::obs::error::ObsError::ConflictingProjection(_))
    ));
    assert!(
        obs.repo
            .get(process, &other_tenant.tenant)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        obs.repo
            .get(process, &tenant)
            .await
            .unwrap()
            .unwrap()
            .deadline_at,
        row.deadline_at
    );
}

/// A conflicting reference cannot redirect an answer or move the original deadline.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_process_keeps_its_first_addressed_market_reference() {
    let (pool, _pg) = pg_pool().await;
    let obs = state(&pool);
    let process = Uuid::new_v4();
    let mut notice = announcement("MSB", false, process, datetime!(2026-11-02 09:00 UTC));
    let reference = notice["data"]["market_reference"].clone();
    for (field, value) in [
        ("/sender/id", "9900357000004"),
        ("/receiver/id", "9900357000028"),
        ("/direction", "outbound"),
        ("/sender/role", "LF"),
        ("/receiver/role", "LF"),
        ("/pruefidentifikator", "21030"),
    ] {
        let mut bad = notice.clone();
        *bad["data"]["market_reference"].pointer_mut(field).unwrap() = value.into();
        assert!(
            matches!(
                project(&obs, &bad).await,
                Err(processd::obs::error::ObsError::ConflictingProjection(_))
            ),
            "{field}"
        );
    }
    assert!(obs.repo.get(process, TENANT).await.unwrap().is_none());
    let mut incomplete = notice.clone();
    incomplete["data"]
        .as_object_mut()
        .unwrap()
        .remove("market_reference");
    project(&obs, &incomplete).await.unwrap();
    assert!(
        obs.repo
            .get(process, TENANT)
            .await
            .unwrap()
            .unwrap()
            .deadline_at
            .is_none()
    );
    project(&obs, &notice).await.unwrap();
    let first = obs.repo.get(process, TENANT).await.unwrap().unwrap();
    notice["data"]["market_reference"]["transaction"] = "2".into();
    assert!(matches!(
        project(&obs, &notice).await,
        Err(processd::obs::error::ObsError::ConflictingProjection(_))
    ));
    let stored = obs.repo.get(process, TENANT).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(stored.market_reference).unwrap(),
        reference
    );
    assert_eq!(stored.deadline_at, first.deadline_at);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_addressed_blocking_order_shows_its_own_answer_and_deadline() {
    let (pool, _pg) = pg_pool().await;
    let obs = state(&pool);
    let at = datetime!(2026-10-02 09:00 UTC);
    let reference = serde_json::json!({"document":"ORDER-42","sender":{"id":"9900357000004","role":"NB"},
        "receiver":{"id":"9900357000028","role":"MSB"}, "direction":"inbound", "pruefidentifikator":"17116"});
    for (workflow, sector, has_deadline) in [
        ("gpke-sperrung-msb", "STROM", true),
        ("geli-gas-sperrung-msb", "GAS", false),
    ] {
        let process = Uuid::new_v4();
        let data = serde_json::json!({"market_reference":reference, "answer_context":"owed", "sparte":sector,
            "own_mp_id":reference["receiver"]["id"], "partner_mp_id":reference["sender"]["id"], "own_role":"MSB"});
        let mut order = event(
            mako_events::mako::PROCESS_INITIATED,
            process,
            17116,
            at,
            data.clone(),
        );
        order["marktrole"] = "MSB".into();
        order["makoworkflow"] = workflow.into();
        for invalid in [
            serde_json::json!(u64::from(u32::MAX) + 1 + 17116),
            (-1).into(),
            "17116".into(),
            serde_json::Value::Null,
        ] {
            let mut bad = order.clone();
            bad["makopid"] = invalid;
            assert!(matches!(
                project(&obs, &bad).await,
                Err(processd::obs::error::ObsError::InvalidPid)
            ));
        }
        for (path, value) in [
            ("/market_reference/direction", "outbound"),
            ("/market_reference/pruefidentifikator", "17115"),
            ("/market_reference/sender/role", "LF"),
            ("/partner_mp_id", "9900357000028"),
            ("/own_mp_id", "9900357000004"),
            ("/answer_context", "expected"),
            ("/sparte", if sector == "GAS" { "STROM" } else { "GAS" }),
        ] {
            let mut bad = order.clone();
            *bad["data"].pointer_mut(path).unwrap() = value.into();
            assert!(
                matches!(
                    project(&obs, &bad).await,
                    Err(processd::obs::error::ObsError::ConflictingProjection(_))
                ),
                "{path}"
            );
        }
        assert!(obs.repo.get(process, TENANT).await.unwrap().is_none());
        let mut sparse = order;
        sparse["data"]
            .as_object_mut()
            .unwrap()
            .remove("market_reference");
        project(&obs, &sparse).await.unwrap();
        let pending = obs.repo.get(process, TENANT).await.unwrap().unwrap();
        assert_eq!(
            pending.answer_context,
            processd::obs::domain::AnswerContext::Unresolved
        );
        assert!(pending.deadline_at.is_none());
        for (kind, time) in [
            (mako_events::mako::PROCESS_INITIATED, at),
            (
                mako_events::mako::PROCESS_COMPLETED,
                at + time::Duration::days(1),
            ),
        ] {
            let mut ce = event(kind, process, 17116, time, data.clone());
            ce["marktrole"] = "MSB".into();
            ce["makoworkflow"] = workflow.into();
            project(&obs, &ce).await.unwrap();
            let stored = obs.repo.get(process, TENANT).await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(stored.market_reference).unwrap(),
                reference
            );
            assert_eq!(
                stored.answer_context,
                processd::obs::domain::AnswerContext::Owed
            );
            assert_eq!(
                stored.deadline_at.map(|d| d.unix_timestamp_nanos() / 1_000),
                has_deadline.then(|| mako_fristen::antwort::antwort_deadline(17116, at)
                    .unwrap()
                    .unix_timestamp_nanos()
                    / 1_000)
            );
            assert_eq!(
                stored.state.is_terminal(),
                kind == mako_events::mako::PROCESS_COMPLETED
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn modell_2_views_identify_two_originals_on_one_location_and_the_party_owing_each_answer() {
    use mako_service::oidc::demo;
    let (pool, _pg) = pg_pool().await;
    let cfg = toml::from_str(include_str!("../../../../../deploy/demo/processd.toml")).unwrap();
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool)
        .await
        .unwrap();
    let endpoint = mako_service::mcp::conformance::Endpoint::serve(app.clone(), "/mcp").await;
    let token = demo::mint(demo::persona("admin").unwrap());
    let at = datetime!(2026-10-02 09:00 UTC);
    let sender = "9900357000004";
    let receiver = "9900357000028";
    let cases = [
        (
            Uuid::new_v4(),
            "REQUEST-1",
            "inbound",
            "owed",
            receiver,
            sender,
        ),
        (
            Uuid::new_v4(),
            "REQUEST-2",
            "outbound",
            "expected",
            sender,
            receiver,
        ),
    ];
    for (kind, when) in [
        (mako_events::mako::PROCESS_INITIATED, at),
        (
            mako_events::mako::PROCESS_COMPLETED,
            at + time::Duration::days(1),
        ),
    ] {
        let initiated = kind == mako_events::mako::PROCESS_INITIATED;
        for (process, transaction, direction, context, own, partner) in cases {
            let reference = serde_json::json!({"document":"REGISTRATION","transaction":transaction,
                "sender":{"id":sender,"role":"NB"}, "receiver":{"id":receiver,"role":"NB"},
                "direction":direction, "pruefidentifikator":"55238"});
            let mut data = serde_json::json!({"market_reference":reference,"malo_id":"51238696012",
                "own_mp_id":own,"partner_mp_id":partner,"answer_context":context,"own_role":"NB","sparte":"STROM"});
            if !initiated {
                data["outcome"] = "rejected".into();
                data["antwortcode"] = "A01".into();
                data["codeliste"] = "E_0510".into();
            }
            let mut ce = event(kind, process, 55238, when, data);
            ce["marktrole"] = "NB".into();
            ce["makoworkflow"] = "emob-anmeldung".into();
            deliver(&app, &ce).await;
            let row = mcp_read(
                &endpoint,
                &token,
                "get_process",
                serde_json::json!({"process_id":process}),
            )
            .await;
            assert_eq!(row["market_reference"], reference);
            assert_eq!(row["answer_context"], context);
            assert_eq!(
                row["state"],
                if initiated { "initiated" } else { "rejected" }
            );
            if context == "owed" {
                let deadline = mako_fristen::antwort::antwort_deadline(55238, at).unwrap();
                let actual =
                    OffsetDateTime::parse(row["deadline_at"].as_str().unwrap(), &Rfc3339).unwrap();
                assert_eq!(actual.unix_timestamp(), deadline.unix_timestamp());
            } else {
                assert!(row["deadline_at"].is_null());
            }
            if !initiated {
                assert_eq!(row["answered_at"], when.format(&Rfc3339).unwrap());
                assert_eq!(
                    processd::klaerfall::signal_of(&ce).is_some(),
                    context == "expected"
                );
            }
        }
        let open = mcp_read(
            &endpoint,
            &token,
            "list_open_processes",
            serde_json::json!({"malos":["51238696012"]}),
        )
        .await;
        let entries = open["prozesse"].as_array().unwrap();
        assert_eq!(entries.len(), if initiated { 2 } else { 0 });
        if initiated {
            for (process, transaction, _, context, _, _) in cases {
                let row = entries
                    .iter()
                    .find(|row| row["process_id"] == process.to_string())
                    .unwrap();
                assert_eq!(row["market_reference"]["transaction"], transaction);
                assert_eq!(row["answer_context"], context);
            }
        }
    }
}

/// A document can contain several transactions. Filters apply before the page limit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn original_transaction_filters_are_exact_on_rest_and_mcp() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use mako_service::oidc::demo;
    use serde_json::json;
    use tower::ServiceExt as _;

    let (pool, _pg) = pg_pool().await;
    let cfg: processd::config::Config =
        toml::from_str(include_str!("../../../../../deploy/demo/processd.toml")).unwrap();
    let tenant = cfg.identity.tenant.clone();
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool.clone())
        .await
        .unwrap();
    let endpoint = mako_service::mcp::conformance::Endpoint::serve(app.clone(), "/mcp").await;
    let token = demo::mint(demo::persona("admin").unwrap());
    let mut obs = state(&pool);
    let at = datetime!(2026-11-02 09:00 UTC);
    let selected = Uuid::new_v4();
    for (owner, doc, tx, id) in [
        (tenant.as_str(), "IFT-21029", "01", selected),
        (tenant.as_str(), "IFT-21029", "1", Uuid::new_v4()),
        (tenant.as_str(), "IFT-Other", "01", Uuid::new_v4()),
        ("another-operator", "IFT-21029", "01", Uuid::new_v4()),
    ] {
        obs.tenant = owner.to_owned();
        let mut notice = announcement("MSB", false, id, at);
        notice["data"]["market_reference"]["document"] = doc.into();
        notice["data"]["market_reference"]["transaction"] = tx.into();
        project(&obs, &notice).await.unwrap();
    }
    let get = async |query: &str| {
        let request = Request::get(format!("/obs/processes?{query}"))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    for bad in [
        "transaction=01",
        "document=%20",
        "document=ABC&transactoin=01",
        "pid=4294967295",
        "answer_context=unknown",
    ] {
        assert_eq!(get(bad).await.status(), 400, "{bad}");
    }
    let read = async |query: &str| {
        let response = get(query).await;
        assert_eq!(response.status(), 200);
        serde_json::from_slice::<Vec<serde_json::Value>>(
            &to_bytes(response.into_body(), 65536).await.unwrap(),
        )
        .unwrap()
    };
    assert_eq!(read("document=IFT-21029").await.len(), 2);
    assert!(
        read("document=IFT-21029&answer_context=expected")
            .await
            .is_empty()
    );
    let rows = read("document=IFT-21029&transaction=01&answer_context=owed&limit=1").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["process_id"], selected.to_string());
    let answer = mcp_read(
        &endpoint,
        &token,
        "list_processes_by_family",
        json!({
            "family":"wim","document":"IFT-21029","transaction":"01","answer_context":"owed","limit":1
        }),
    )
    .await;
    let page = mcp_read(
        &endpoint,
        &token,
        "list_processes_by_family",
        json!({
            "family":"wim","document":"IFT-21029","limit":1
        }),
    )
    .await;
    assert_eq!(page["count"], 1);
    assert_eq!(page["saturated"], true);
    assert_eq!(answer["saturated"], false);
    assert_eq!(answer["count"], 1, "{answer}");
    assert_eq!(
        answer["processes"][0]["market_reference"],
        rows[0]["market_reference"]
    );
}
