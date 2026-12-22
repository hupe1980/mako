//! ESS delivery under the German TSOs' *Regelungen zum sicheren Austausch im
//! Fahrplanprozess* v2.3, §§3.1, 4.1, 4.3.1, 5.2–5.6 and Table 5-1 (pp. 7, 9, 11–12, 14–17).

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, ensure};
use asx::as4::{As4, Message};
use asx::testkit::loopback::Loopback;
use asx::testkit::pki::{KeyAlg, TestCa};
use entsoe::jiff::civil::date;
use entsoe::schedule::{Flow, Imbalance, Quantity, ScheduleMessage, Series};
use mako_as4::{
    LocalIdentity, PartnerDirectory, PartnerEntry, Service, client_builder,
    constants::PAYLOAD_MIME_TYPE,
};
use rubo4e::identifiers::{BilanzierungsgebietId, BilanzkreisId, EicCode, MarktpartnerId};

#[derive(Clone)]
struct ScheduleRoute {
    sender: BilanzkreisId,
    receiver: EicCode,
    area: BilanzierungsgebietId,
    bkv_mp_id: MarktpartnerId,
    tso_mp_id: MarktpartnerId,
}

impl ScheduleRoute {
    fn partner<'a>(
        &self,
        identity: &LocalIdentity,
        partners: &'a PartnerDirectory,
    ) -> anyhow::Result<&'a asx::Partner> {
        ensure!(
            self.bkv_mp_id != self.tso_mp_id,
            "distinct role MP-IDs required"
        );
        ensure!(
            identity.mp_id == self.bkv_mp_id.as_ref(),
            "BKV identity mismatch"
        );
        partners
            .deliverable(self.tso_mp_id.as_ref())
            .context("ÜNB certificate missing")
    }

    fn payload(&self, schedule: &ScheduleMessage) -> anyhow::Result<asx::Payload> {
        ensure!(
            schedule.sender.as_str() == self.sender.as_ref(),
            "sender EIC"
        );
        ensure!(
            schedule.receiver.as_str() == self.receiver.as_ref(),
            "receiver EIC"
        );
        ensure!(schedule.area.as_str() == self.area.as_ref(), "control area");
        Ok(
            asx::Payload::new(schedule.to_xml()?.into_bytes(), PAYLOAD_MIME_TYPE)
                .property("BDEWDocumentType", "A01")
                .property("BDEWFulfillmentDate", schedule.day.to_string())
                .property("BDEWDocumentNo", schedule.revision.to_string())
                .property("BDEWSubjectPartyID", schedule.sender.as_str())
                .property("BDEWSubjectPartyRole", "A08"),
        )
    }
}

fn route() -> ScheduleRoute {
    ScheduleRoute {
        sender: BilanzkreisId::new("11XSUEDWESTSTRO8").unwrap(),
        receiver: EicCode::new("10XDE-EON-NETZ-C").unwrap(),
        area: BilanzierungsgebietId::new("10YDE-EON------1").unwrap(),
        bkv_mp_id: MarktpartnerId::from_base("990035700000").unwrap(),
        tso_mp_id: MarktpartnerId::from_base("990035700001").unwrap(),
    }
}

fn document(route: &ScheduleRoute) -> ScheduleMessage {
    ScheduleMessage {
        id: "DailyTrade".into(),
        revision: 1,
        sender: route.sender.as_ref().parse().unwrap(),
        receiver: route.receiver.as_ref().parse().unwrap(),
        area: route.area.as_ref().parse().unwrap(),
        day: date(2026, 10, 25),
        created_at: "2026-10-24T10:00:00Z".parse().unwrap(),
        series: vec![Series {
            id: "Sale".into(),
            revision: 1,
            flow: Flow::Sale {
                to: "11XENAGISME----J".parse().unwrap(),
            },
            quantities: vec![Quantity::from_kw(42).unwrap(); 100],
        }],
    }
}

/// A retry must reproduce the exact bytes covered by the original receipt.
#[test]
fn sale_and_purchase_keep_their_wire_bytes() {
    use sha2::{Digest, Sha256};

    let route = route();
    let mut doc = document(&route);
    let digest = |doc: &ScheduleMessage| {
        hex::encode(Sha256::digest(route.payload(doc).unwrap().bytes().as_ref()))
    };
    assert_eq!(
        digest(&doc),
        "f758d0a171f2c7d970473d50fab95481015d69c46fd4c92978a9ca5d1430aef1"
    );
    doc.series[0].id = "Purchase".into();
    doc.series[0].flow = Flow::Purchase {
        from: "11XENAGISME----J".parse().unwrap(),
    };
    assert_eq!(
        digest(&doc),
        "e77f4ad6afc043d40d146cfbb4dc3f0098be2bea463b92ce7613cbd848f73c34"
    );
}

#[test]
fn a_y_coded_group_receives_the_last_quarter_of_the_long_day() {
    let mut route = route();
    route.sender = BilanzkreisId::new("11YD-1234-0001-T").unwrap();
    let mut doc = document(&route);
    doc.series[0].id = "Purchase".into();
    doc.series[0].flow = Flow::Purchase {
        from: "11YD-1234-0002-Q".parse().unwrap(),
    };
    doc.series.push(Series {
        id: "Consumption".into(),
        revision: 1,
        flow: Flow::Consumption,
        quantities: vec![Quantity::from_kw(42).unwrap(); 100],
    });
    assert!(doc.imbalances().unwrap().is_empty());
    doc.series[1].quantities[99] = Quantity::from_kw(41).unwrap();
    assert_eq!(
        doc.imbalances().unwrap(),
        [Imbalance {
            position: 100,
            kw: 1
        }]
    );
    let payload = route.payload(&doc).unwrap();
    let xml = std::str::from_utf8(payload.bytes().as_ref()).unwrap();
    assert!(xml.contains(r#"<InParty v="11YD-1234-0001-T""#));
    assert!(xml.contains(r#"<OutParty v="11YD-1234-0002-Q""#));
}

#[tokio::test]
async fn the_bound_bkv_delivers_one_verified_fp_document_on_retry() {
    let route = route();
    let doc = document(&route);
    let ca = TestCa::sm_pki();
    let crl = ca
        .crl_signer("CCRL-S", KeyAlg::EcBrainpoolP256r1)
        .certificate();
    let bkv = ca.bdew_party(route.bkv_mp_id.as_ref());
    let tso = ca.bdew_party(route.tso_mp_id.as_ref());
    let identity = LocalIdentity {
        mp_id: bkv.id.clone(),
        agency: "293".into(),
        signer: bkv.signing.key_pair(),
        decrypter: bkv.encryption.key_pair(),
        retired_decrypters: vec![],
        tls: bkv.tls.key_pair(),
    };
    let network = Loopback::new();
    let mut directory = PartnerDirectory::default();
    let mut self_route = route.clone();
    self_route.tso_mp_id = self_route.bkv_mp_id.clone();
    assert_eq!(
        self_route
            .partner(&identity, &directory)
            .err()
            .unwrap()
            .to_string(),
        "distinct role MP-IDs required"
    );
    assert_eq!(
        route
            .partner(&identity, &directory)
            .err()
            .unwrap()
            .to_string(),
        "ÜNB certificate missing"
    );
    let wrong_identity = LocalIdentity {
        mp_id: tso.id.clone(),
        ..identity.clone()
    };
    assert_eq!(
        route
            .partner(&wrong_identity, &directory)
            .err()
            .unwrap()
            .to_string(),
        "BKV identity mismatch"
    );
    directory
        .insert(PartnerEntry {
            mp_id: tso.id.clone(),
            agency: "293".into(),
            encryption_cert: Some(tso.encryption.certificate()),
            signing_certs: vec![tso.signing.certificate()],
            endpoint: None,
        })
        .unwrap();
    let partner = route.partner(&identity, &directory).unwrap();
    let sender = client_builder(&identity, ca.anchor(), crl.clone(), &directory)
        .http_client(network.clone())
        .build()
        .unwrap();
    let recipient = As4::builder(asx::Profile::bdew())
        .local(tso.local())
        .trust_anchor(ca.anchor())
        .crl_signer(crl)
        .partner(bkv.partner(bkv.endpoint.as_deref().unwrap()))
        .http_client(network.clone())
        .build()
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let delivered = Arc::clone(&seen);
    network.mount(
        tso.endpoint.as_deref().unwrap(),
        recipient.inbound(
            asx::MemoryDedup::default(),
            move |msg: asx::Verified<asx::as4::UserMessage>| {
                let delivered = Arc::clone(&delivered);
                async move {
                    assert_eq!(msg.service(), Service::Fahrplan.uri());
                    assert_eq!(
                        msg.action(),
                        "http://docs.oasis-open.org/ebxml-msg/as4/200902/action"
                    );
                    assert_eq!(msg.payloads().len(), 1);
                    delivered
                        .lock()
                        .unwrap()
                        .push((msg.from().to_owned(), msg.payloads()[0].clone()));
                    Ok(())
                }
            },
        ),
    );
    let stamp = SystemTime::now();
    let id = "schedule1@mako.test";
    for field in ["sender EIC", "receiver EIC", "control area"] {
        let mut other = document(&route);
        match field {
            "sender EIC" => other.sender = "11XENAGISME----J".parse().unwrap(),
            "receiver EIC" => other.receiver = "10X1001A1001A450".parse().unwrap(),
            _ => other.area = "10Y1001A1001A39I".parse().unwrap(),
        }
        assert_eq!(route.payload(&other).err().unwrap().to_string(), field);
    }
    let mut incomplete = document(&route);
    incomplete.series[0].quantities.pop();
    assert!(route.payload(&incomplete).is_err());
    assert_eq!(network.requests(), 0);

    let test = sender
        .send(
            Message::ping(partner)
                .service(Service::Fahrplan.uri())
                .message_id("fp-test@mako.test"),
        )
        .await
        .unwrap();
    assert!(test.is_nrr());
    assert!(test.evidence().is_test());
    assert_eq!(test.evidence().message_id(), "fp-test@mako.test");
    assert_eq!(test.evidence().local_party(), bkv.id);
    assert_eq!(test.evidence().partner(), tso.id);
    assert_eq!(test.evidence().signer(), Some(tso.signing.certificate()));
    assert!(seen.lock().unwrap().is_empty());
    let payload = route.payload(&doc).unwrap();
    let before = network.requests();
    assert!(
        sender
            .send(
                Message::ping(partner)
                    .service(Service::Fahrplan.uri())
                    .payload(payload.clone())
            )
            .await
            .is_err()
    );
    assert_eq!(network.requests(), before);
    let message = || {
        Message::to(partner)
            .service(Service::Fahrplan.uri())
            .message_id(id)
            .timestamp(stamp)
            .payload(payload.clone())
    };
    let receipt = sender.send(message()).await.unwrap();
    let duplicate = sender.send(message()).await.unwrap();
    for ack in [receipt, duplicate] {
        assert!(ack.message_id().is_some());
        assert!(ack.is_nrr());
        assert!(!ack.evidence().is_test());
        assert!(!ack.evidence().references().is_empty());
        assert_eq!(ack.evidence().message_id(), id);
    }
    network.intercept(|response| *response.body_mut() = Default::default());
    assert!(sender.send(message()).await.is_err());
    let messages = seen.lock().unwrap();
    let [(from, payload)] = messages.as_slice() else {
        panic!("expected one verified schedule")
    };
    assert_eq!(from, &bkv.id);
    assert_eq!(payload.bytes().as_ref(), doc.to_xml().unwrap().as_bytes());
    assert_eq!(payload.mime_type(), PAYLOAD_MIME_TYPE);
    let properties: Vec<_> = payload
        .properties()
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        properties,
        [
            ("BDEWDocumentType", "A01"),
            ("BDEWFulfillmentDate", "2026-10-25"),
            ("BDEWDocumentNo", "1"),
            ("BDEWSubjectPartyID", route.sender.as_ref()),
            ("BDEWSubjectPartyRole", "A08"),
        ]
    );
}

fn render_pool(input: &serde_json::Value, revision: &str) -> std::process::Output {
    render_with_replay(input, revision, &release_replay(&input["day"]))
}

fn release_replay(day: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "day":day,"at":"2026-03-28T09:00:00Z","identical":true,
        "digest_recorded":"a".repeat(64),"digest_recomputed":"a".repeat(64),
        "routes_recorded":"70b43be1597ad31ff832a2609364ddfe2f58a3df38ec09ea7650483e35c521cc",
        "seq":12,"differences":[],"routes_current_match":false,
        "intraday":[
            {"auction":"ida1","seq":13,"digest_recorded":"b".repeat(64),"identical":true,"problem":null},
            {"auction":"ida3","seq":16,"digest_recorded":"c".repeat(64),"identical":true,"problem":null}
        ]
    })
}

fn render_with_replay(
    input: &serde_json::Value,
    revision: &str,
    replay: &serde_json::Value,
) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    let replay_file = dir.path().join("replay.json");
    std::fs::write(&replay_file, serde_json::to_vec(replay).unwrap()).unwrap();
    let file = dir.path().join("nomination.json");
    std::fs::write(&file, serde_json::to_vec(input).unwrap()).unwrap();
    std::process::Command::new(env!("CARGO_BIN_EXE_makod"))
        .env("MAKOD_CONFIG", dir.path().join("absent.toml"))
        .arg("fahrplan")
        .arg(file)
        .arg("--replay")
        .arg(replay_file)
        .args([
            "--pool",
            "nord",
            "--revision",
            revision,
            "--message-id",
            "DailyTrade",
            "--created-at",
            "2026-03-28T10:00:00Z",
        ])
        .output()
        .unwrap()
}

/// The approved digest covers both series and the technical submitter. The sender is the pool.
#[test]
fn frozen_nomination_covers_the_berlin_day_and_rejects_drift_before_output() {
    for (day, start, end, n, digest) in [
        (
            "2026-03-29",
            "2026-03-28T23:00:00Z",
            "2026-03-29T22:00:00Z",
            92,
            "d8f85711653c4e1937757c273bdccc19b9a8f750ee62f526413412361139b1cf",
        ),
        (
            "2026-12-16",
            "2026-12-15T23:00:00Z",
            "2026-12-16T23:00:00Z",
            96,
            "162478f480f603fe30af13749c19c4dcabd8c82475493e2361745ed8ffe81411",
        ),
        (
            "2026-10-25",
            "2026-10-24T22:00:00Z",
            "2026-10-25T23:00:00Z",
            100,
            "d8b06b2a859f630004b90549efd5d4e5b9edd5062bf254b2fd0113cd7c654bda",
        ),
    ] {
        let revision = format!("sha256:{digest}");
        let mut sell = vec![0; n];
        sell[0] = 42;
        let mut buy = vec![0; n];
        buy[n - 1] = 37;
        let input = serde_json::json!({
            "day":day,"start_utc":start,"end_utc":end,"resolution":"PT15M","quarters":n,"revision":revision,
            "release":{"digest":"a".repeat(64),"at":"2026-03-28T09:00:00Z"},
            "pools":[{"pool":"nord","name":"Nord","sell_kw":sell,"buy_kw":buy,
                "route":{"sender":"11XFLEXPOOLNORDQ","balance_group":"11XFLEXPOOLNORDQ",
                    "counterparty":"11XFLEXPOOL-TRDF","control_area":"10YDE-EON------1",
                    "tso":"10XDE-EON-NETZ-C","tso_mp_id":"9900357000004","submitter":"9900555000005"}}]
        });
        let result = render_pool(&input, &revision);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let xml = String::from_utf8(result.stdout).unwrap();
        assert_eq!(xml.matches("<Pos ").count(), 2 * n);
        assert!(xml.contains(r#"<SenderIdentification v="11XFLEXPOOLNORDQ""#));
        assert!(xml.contains(r#"<Pos v="1"/><Qty v="0.042"/>"#));
        assert!(xml.contains(&format!(r#"<Pos v="{n}"/><Qty v="0.037"/>"#)));
        assert_eq!(xml.as_bytes(), render_pool(&input, &revision).stdout);
        if n == 100 {
            for (path, value) in [
                ("/day", "2026-10-24".into()),
                ("/routes_recorded", serde_json::Value::Null),
                ("/routes_recorded", "b".repeat(64).into()),
                ("/digest_recomputed", "b".repeat(64).into()),
                ("/digest_recorded", "b".repeat(64).into()),
                ("/identical", false.into()),
                ("/differences", serde_json::json!(["rules changed"])),
                ("/intraday/0/identical", false.into()),
                ("/intraday/0/problem", "withdrawn".into()),
                ("/intraday/0/digest_recorded", "A".repeat(64).into()),
                ("/intraday/0/digest_recorded", "a".repeat(63).into()),
                ("/intraday/0/auction", "ida4".into()),
                ("/intraday/1/auction", "ida1".into()),
                ("/intraday/0/seq", 12.into()),
                ("/intraday/1/seq", 13.into()),
            ] {
                let mut replay = release_replay(&input["day"]);
                *replay.pointer_mut(path).unwrap() = value;
                let output = render_with_replay(&input, &revision, &replay);
                assert!(
                    !output.status.success() && output.stdout.is_empty(),
                    "{path}"
                );
            }
            for (path, value) in [
                ("/pools/0/route/submitter", serde_json::Value::Null),
                ("/pools/0/route/sender", "11XFLEXPOOLSUEDG".into()),
                ("/pools/0/sell_kw/0", 43.into()),
                ("/pools/0/buy_kw/0", 1.into()),
                ("/pools/0/route", serde_json::Value::Null),
                ("/end_utc", start.into()),
                ("/revision", "stale".into()),
                ("/release/digest", "b".repeat(64).into()),
                ("/release/at", "2026-03-28T09:00:01Z".into()),
            ] {
                let mut changed = input.clone();
                *changed.pointer_mut(path).unwrap() = value;
                let output = render_pool(&changed, &revision);
                assert!(
                    !output.status.success() && output.stdout.is_empty(),
                    "{path}"
                );
            }
        }
    }
}
