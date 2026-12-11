//! ESS delivery under the German TSOs' *Regelungen zum sicheren Austausch im
//! Fahrplanprozess* v2.3, §§3.1, 4.1, 5.2–5.6 and Table 5-1 (pp. 7, 9, 14–17).

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::{Context, ensure};
use asx::as4::{As4, Message};
use asx::testkit::loopback::Loopback;
use asx::testkit::pki::{KeyAlg, TestCa};
use entsoe::jiff::civil::date;
use entsoe::schedule::{Quantity, ScheduleMessage, TradeSeries};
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
        series: vec![TradeSeries {
            id: "Sale".into(),
            revision: 1,
            delivering: route.sender.as_ref().parse().unwrap(),
            receiving: "11XENAGISME----J".parse().unwrap(),
            quantities: vec![Quantity::from_kw(42).unwrap(); 100],
        }],
    }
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
            "sender EIC" => other.sender = doc.series[0].receiving,
            "receiver EIC" => other.receiver = "10X1001A1001A450".parse().unwrap(),
            _ => other.area = "10Y1001A1001A39I".parse().unwrap(),
        }
        assert_eq!(route.payload(&other).err().unwrap().to_string(), field);
    }
    let mut incomplete = document(&route);
    incomplete.series[0].quantities.pop();
    assert!(route.payload(&incomplete).is_err());
    assert_eq!(network.requests(), 0);

    let payload = route.payload(&doc).unwrap();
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
