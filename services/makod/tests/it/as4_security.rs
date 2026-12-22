//! The AS4 boundary on `asx` 0.24: makod's clients against a BDEW partner
//! client over an in-process loopback or a socket-bound TLS MSH, with test
//! SM-PKI material.
//!
//! The partner is a real `asx::as4::As4` client of its own; nothing here
//! weakens a check. `asx::testkit::pki::TestCa::sm_pki()` plays the SM-PKI
//! root and issues each MP-ID separate signing, encryption and TLS key pairs
//! with the MP-ID as subject OU and its AS4 address as the one URI subject
//! alternative name; `asx::testkit::loopback::Loopback` carries the requests
//! and serves each test CA's CRL, `asx::testkit::tls::TlsMsh` is a real MSH on
//! 127.0.0.1 that requires a client certificate.
//!
//! | Test | Contract |
//! |---|---|
//! | `slatedb_dedup_conforms` | `SlateDbDedup` is an `asx::DedupStore`: atomic claim, token-fenced settlement |
//! | `an_outbound_message_is_delivered_with_its_receipt_evidence` | send: Service MP, `{outbox id}@{domain}`, Kap. 2.12 file name, receipt evidence kept |
//! | `a_retry_resends_the_first_attempts_message_id_and_timestamp` | the retry's `eb:MessageId`, `eb:Timestamp` and digests are the first attempt's |
//! | `a_partner_refusal_is_retried_and_a_receipt_failure_is_not_acknowledged` | delivery errors stay in the outbox |
//! | `an_interchange_from_a_configured_partner_is_routed` | inbound: verified, dispatched, receipted |
//! | `a_refusal_is_dead_lettered_before_the_claim_is_released_for_good` | dead letter before the claim settles, `EBMS:0004` not retried |
//! | `an_unrecorded_refusal_is_retryable` | dead-letter write fails → `EBMS:0202`, the retry is reprocessed |
//! | `an_accepted_interchange_settles_after_its_dead_letters` | dead letters before `accept` |
//! | `an_unconfigured_sender_is_refused_under_nur_konfigurierte` | `[policy.as4] unbekannte_absender` default |
//! | `an_unconfigured_sender_is_served_under_bdew_ou_zulassen` | Kap. 2.3.2 option |
//! | `a_tampered_request_is_refused_ebms_0101` | signature integrity |
//! | `an_interchange_to_another_own_mp_id_passes_the_recipient_guard` | UNB DE0010: every own MP-ID of a combined-role instance |
//! | `an_unparseable_interchange_is_dead_lettered` | no `UNB`, no guard skipped silently: the file is recorded and refused |
//! | `an_interchange_under_another_sender_is_refused` | UNB DE0004 is the authenticated `eb:From` |
//! | `a_named_de0004_ausnahme_admits_the_represented_sender` | `[[as4.partner]] de0004_ausnahme` |
//! | `a_rotated_identity_serves_without_a_restart` | new key material mid-run; the replaced encryption key still decrypts (AS4 2.6 Kap. 5.3) |
//! | `the_part_properties_travel_with_the_message` | Kap. 6: the four `eb:PartProperties` from the EDIFACT envelope |
//! | `an_expansion_beyond_the_message_limit_is_refused_ebms_0303` | gzip expands to at most `MAX_MESSAGE_BYTES` per message |
//! | `the_tls_identity_reaches_the_handshake` | mutual TLS: `[party.as4]` TLS certificate presented, SNI the endpoint's host |
//! | `a_tls_refusal_is_a_retryable_transport_error` | a server outside the SM-PKI root: nothing written, the outbox retries |

use std::sync::{Arc, Mutex};

use asx::testkit::loopback::Loopback;
use asx::testkit::pki::{KeyAlg, TestCa, TestParty};
use asx::{BoxFuture, Claim, ClaimToken, DedupStore};
use mako_as4::{LocalIdentity, MessageIdDomain, PartnerDirectory, PartnerEntry};
use mako_engine::dead_letter::{DeadLetterReason, DeadLetterSink, RejectFuture};
use mako_engine::error::EngineError;
use mako_engine::store_slatedb::SlateDbStore;
use makod::as4_clients::{As4Clients, As4Setup};
use makod::as4_evidence::As4Evidence;
use makod::as4_ingest::{self, BdewAs4IngestHandler, SlateDbDedup};
use makod::config::UnbekannteAbsender;

/// makod's own MP-ID (NB).
const OWN: &str = "9900001000001";
/// makod's second own MP-ID (MSB) — a combined-role instance.
const OWN_MSB: &str = "9900001000004";
/// The configured partner (LF).
const PARTNER: &str = "9900001000002";
/// A market participant with an SM-PKI certificate and no `[[as4.partner]]`.
const STRANGER: &str = "9900001000003";

const OWN_URL: &str = "https://makod.test/as4/inbox/9900001000001";
const PARTNER_URL: &str = "https://partner.test/as4/inbox/9900001000002";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

// ── Fixture ───────────────────────────────────────────────────────────────────

/// One SM-PKI, makod's party, the partner and a stranger.
struct Pki {
    ca: TestCa,
    crl_signer: asx::Certificate,
    own: TestParty,
    partner: TestParty,
    stranger: TestParty,
}

impl Pki {
    fn new() -> Self {
        let ca = TestCa::sm_pki();
        let crl_signer = ca
            .crl_signer("CCRL-S(Root)", KeyAlg::EcBrainpoolP256r1)
            .certificate();
        Self {
            own: ca.bdew_party_at(OWN, OWN_URL),
            partner: ca.bdew_party_at(PARTNER, PARTNER_URL),
            stranger: ca.bdew_party(STRANGER),
            crl_signer,
            ca,
        }
    }

    /// makod's clients, built the way the preflight builds them.
    fn makod(&self, loopback: &Loopback, policy: UnbekannteAbsender) -> As4Clients {
        self.makod_with(loopback, policy, std::collections::BTreeMap::new())
    }

    /// makod's clients with `[[as4.partner]] de0004_ausnahme` entries.
    fn makod_with(
        &self,
        loopback: &Loopback,
        policy: UnbekannteAbsender,
        de0004_ausnahmen: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) -> As4Clients {
        As4Clients::build_with_http(
            self.setup(&self.own, policy, de0004_ausnahmen),
            loopback.clone(),
        )
        .expect("makod's clients build")
    }

    /// makod's AS4 configuration with `own` as its identity.
    fn setup(
        &self,
        own: &TestParty,
        policy: UnbekannteAbsender,
        de0004_ausnahmen: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) -> As4Setup {
        let mut partners = PartnerDirectory::default();
        partners
            .insert(PartnerEntry {
                mp_id: PARTNER.to_owned(),
                agency: "293".to_owned(),
                endpoint: Some(PARTNER_URL.to_owned()),
                encryption_cert: Some(self.partner.encryption.certificate()),
                signing_certs: vec![self.partner.signing.certificate()],
            })
            .unwrap();
        As4Setup {
            domain: MessageIdDomain::parse("as4.makod.test").unwrap(),
            trust_anchor: self.ca.anchor(),
            crl_signer: self.crl_signer.clone(),
            identities: vec![LocalIdentity {
                mp_id: OWN.to_owned(),
                agency: "293".to_owned(),
                signer: own.signing.key_pair(),
                decrypter: own.encryption.key_pair(),
                retired_decrypters: Vec::new(),
                tls: own.tls.key_pair(),
            }],
            partners,
            unbekannte_absender: policy,
            de0004_ausnahmen,
        }
    }

    /// A counterparty's own `asx` client, with makod as its partner.
    fn counterparty(&self, party: &TestParty, loopback: &Loopback) -> asx::as4::As4 {
        self.counterparty_of(party, &self.own, loopback)
    }

    /// A counterparty's client that knows makod as `makod` — the certificates
    /// it encrypts to and pins.
    fn counterparty_of(
        &self,
        party: &TestParty,
        makod: &TestParty,
        loopback: &Loopback,
    ) -> asx::as4::As4 {
        asx::as4::As4::builder(asx::Profile::bdew())
            .local(party.local())
            .trust_anchor(self.ca.anchor())
            .crl_signer(self.crl_signer.clone())
            .partner(makod.partner(OWN_URL))
            .http_client(loopback.clone())
            .build()
            .expect("the counterparty builds")
    }
}

/// The settlement log shared by the recording dedup store and dead-letter
/// sink, so a test reads the order of the two.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<&'static str>>>);

impl Log {
    fn push(&self, e: &'static str) {
        self.0.lock().unwrap().push(e);
    }
    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// `SlateDbDedup` that logs every phase it is asked for.
#[derive(Clone, Debug)]
struct RecordingDedup {
    inner: SlateDbDedup,
    lose_settlement: Arc<std::sync::atomic::AtomicBool>,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl DedupStore for RecordingDedup {
    fn claim<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Claim, BoxError>> {
        self.log.lock().unwrap().push("claim");
        self.inner.claim(key)
    }
    fn accept<'a>(
        &'a self,
        key: &'a str,
        t: &'a ClaimToken,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.lock().unwrap().push("accept");
        if self
            .lose_settlement
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Box::pin(async move {
                self.inner.abandon(key, t).await?;
                Err("claim settlement unavailable".into())
            });
        }
        self.inner.accept(key, t)
    }
    fn abandon<'a>(
        &'a self,
        key: &'a str,
        t: &'a ClaimToken,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.log.lock().unwrap().push("abandon");
        self.inner.abandon(key, t)
    }
}

/// A dead-letter sink that logs, and fails while `fail` is set.
struct RecordingSink {
    log: Log,
    fail: Arc<std::sync::atomic::AtomicBool>,
    reasons: Mutex<Vec<String>>,
}

impl DeadLetterSink for RecordingSink {
    fn reject<'a>(&'a self, reason: &'a DeadLetterReason) -> RejectFuture<'a> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            self.log.push("dead_letter_failed");
            return Box::pin(std::future::ready(Err(EngineError::dead_letter(
                "the dead-letter store is closed",
            ))));
        }
        self.log.push("dead_letter");
        self.reasons.lock().unwrap().push(reason.to_string());
        Box::pin(std::future::ready(Ok(())))
    }

    /// The answer a refusal owes is part of the same record here.
    fn reject_answered<'a>(
        &'a self,
        reason: &'a DeadLetterReason,
        _answers: &'a [mako_engine::outbox::OutboxMessage],
        _deadlines: &'a [mako_engine::deadline::Deadline],
        _receipt: Option<&'a mako_engine::event_store::CorrelationEntry>,
    ) -> RejectFuture<'a> {
        self.reject(reason)
    }
}

fn registry() -> Arc<makod::party_registry::MpIdRegistry> {
    use makod::config::PartyConfig;
    Arc::new(
        makod::party_registry::MpIdRegistry::from_config(&[
            PartyConfig {
                mp_id: OWN.to_owned(),
                roles: vec!["NB".to_owned()],
                primary: true,
                agency: None,
                as4: None,
            },
            PartyConfig {
                mp_id: OWN_MSB.to_owned(),
                roles: vec!["MSB".to_owned()],
                primary: false,
                agency: None,
                as4: None,
            },
        ])
        .unwrap(),
    )
}

/// makod's inbox for `OWN` behind `loopback`, dispatching into `store` (or
/// routing nothing when `dispatch` is false), with the recording seams.
struct Inbox {
    log: Log,
    lose_settlement: Arc<std::sync::atomic::AtomicBool>,
    fail_dead_letters: Arc<std::sync::atomic::AtomicBool>,
    sink: Arc<RecordingSink>,
    store: SlateDbStore,
}

async fn mount_inbox(
    pki: &Pki,
    loopback: &Loopback,
    policy: UnbekannteAbsender,
    dispatch: bool,
) -> Inbox {
    mount_inbox_with(pki.makod(loopback, policy), loopback, dispatch).await
}

/// [`mount_inbox`] with makod's clients built by the caller.
async fn mount_inbox_with(clients: As4Clients, loopback: &Loopback, dispatch: bool) -> Inbox {
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let registry = registry();
    let tenant = mako_engine::ids::TenantId::from_tenant(OWN);
    let log = Log::default();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sink = Arc::new(RecordingSink {
        log: log.clone(),
        fail: Arc::clone(&fail),
        reasons: Mutex::new(Vec::new()),
    });
    let mut pid_router = mako_engine::pid_router::PidRouter::new();
    let dispatcher = if dispatch {
        // 55001 — Anmeldung Lieferbeginn (LF → NB), spawn-capable on the NB side.
        pid_router.register(55001, "gpke-supplier-change");
        for pid in [13022, 21038] {
            pid_router.register(pid, mako_redispatch::aktivierung::WORKFLOW_NAME);
        }
        pid_router.register(21029, "wim-ersteinbau");
        Some(Arc::new(
            makod::ingest_dispatcher::EdifactIngestDispatcher::new(
                Arc::new(store.clone()),
                store.as_snapshot_store(),
                100,
                tenant,
            )
            .with_mp_id_registry(Arc::clone(&registry)),
        ))
    } else {
        None
    };
    let state = Arc::new(makod::edifact_api::EdifactApiState {
        platform: Arc::new(edi_energy::Platform::with_all_profiles()),
        pid_router,
        mp_id_registry: Arc::clone(&registry),
        cedar: Arc::new(makod::cedar_authz::CedarAuthorizer::unauthenticated().unwrap()),
        max_body_bytes: 64 << 20,
        partner_store: None,
        tenant_id: tenant,
        dl_sink: Arc::clone(&sink) as Arc<dyn DeadLetterSink>,
        dispatcher,
        contrl_ack: None,
    });
    let mut handler = BdewAs4IngestHandler::new(
        state,
        OWN,
        clients.clone(),
        As4Evidence::new(store.clone(), tenant),
    );
    if dispatch {
        handler = handler.with_contrl_ack(Arc::new(makod::contrl_ack::ContrlAckService::new(
            Arc::new(store.clone()),
            tenant,
            registry,
        )));
    }
    let handler = Arc::new(handler);
    let lose_settlement = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dedup = RecordingDedup {
        lose_settlement: Arc::clone(&lose_settlement),
        inner: SlateDbDedup::new(
            store.as_inbox_store(),
            mako_engine::ids::TenantId::from_tenant(OWN),
            OWN,
        ),
        log: Arc::clone(&log.0),
    };
    loopback.mount(
        OWN_URL,
        as4_ingest::inbound(dedup, handler).unwrap().unwrap(),
    );
    Inbox {
        log,
        lose_settlement,
        fail_dead_letters: fail,
        sink,
        store,
    }
}

/// A UTILMD 55001 Übertragungsdatei from `from` to `to`, rendered by makod's
/// own renderer with `from` as the sending party.
fn utilmd_55001(from: &str, to: &str) -> Vec<u8> {
    use makod::config::PartyConfig;
    let sender_registry = makod::party_registry::MpIdRegistry::from_config(&[PartyConfig {
        mp_id: from.to_owned(),
        roles: vec!["LF".to_owned()],
        primary: true,
        agency: None,
        as4: None,
    }])
    .unwrap();
    let msg = crate::support::outbox_message(
        "UTILMD",
        to,
        serde_json::json!({
            "pid": 55001,
            "sender": from,
            "receiver": to,
            "malo": "51238696781",
            "process_date": "2026-03-01",
            "bilanzkreis": "11XBK-EEG------Q",
            "transaktionsgrund": "E03",
            "kundengruppe": "Z15",
            "enfg_grundlage": "ZG0",
            "kunde_name": "Mustermann, Max",
            "kunde_anschrift": { "strasse": "Musterstr. 1", "plz": "10115", "ort": "Berlin", "land": "DE" },
        }),
    );
    makod::edifact_renderer::render_to_wire_bytes(&msg, &sender_registry)
        .expect("renders")
        .bytes
}

fn push(to: &asx::Partner, bytes: Vec<u8>, id: &str) -> asx::as4::Message {
    asx::as4::Message::to(to)
        .service(mako_as4::Service::Marktprozesse.uri())
        .message_id(format!("{id}@partner.test"))
        .payload(asx::Payload::new(
            bytes,
            mako_as4::constants::PAYLOAD_MIME_TYPE,
        ))
}

// ── Dedup ─────────────────────────────────────────────────────────────────────

/// The persisted lease uses wall time. Four seconds gives the testkit its
/// full one-second scheduling margin on each side of expiry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slatedb_dedup_conforms() {
    #[derive(Debug)]
    struct Harness;
    impl asx::testkit::dedup::DedupHarness for Harness {
        type Store = SlateDbDedup;

        fn open(&self) -> SlateDbDedup {
            // The testkit requests a fresh store synchronously for each check.
            let store = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(SlateDbStore::open_in_memory())
            })
            .expect("open the in-memory SlateDB");
            SlateDbDedup::new(
                store.as_inbox_store().with_claim_lease(self.lease()),
                mako_engine::ids::TenantId::from_tenant(OWN),
                OWN,
            )
        }

        fn lease(&self) -> std::time::Duration {
            std::time::Duration::from_secs(4)
        }
    }

    let failures = asx::testkit::dedup::conformance(&Harness).await;
    assert!(failures.is_empty(), "{failures:#?}");
}

// ── Outbound ──────────────────────────────────────────────────────────────────

/// One message the partner's handler saw: message id, service, payload,
/// payload name and the evidence as JSON.
type Seen = (
    String,
    String,
    Vec<u8>,
    Option<String>,
    serde_json::Value,
    Vec<(String, String)>,
);

/// What the partner's handler saw.
#[derive(Clone, Default)]
struct Received(Arc<Mutex<Vec<Seen>>>);

/// Mount the partner's inbox; its handler refuses (retryably) the first
/// `refuse_first` messages, then accepts.
fn mount_partner(pki: &Pki, loopback: &Loopback, refuse_first: usize) -> Received {
    let received = Received::default();
    let seen = received.clone();
    let partner = pki.counterparty(&pki.partner, loopback);
    let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    loopback.mount(
        PARTNER_URL,
        partner.inbound(
            asx::MemoryDedup::default(),
            move |msg: asx::Verified<asx::as4::UserMessage>| {
                let seen = seen.clone();
                let refused = Arc::clone(&refused);
                async move {
                    let payload = &msg.payloads()[0];
                    seen.0.lock().unwrap().push((
                        msg.message_id().to_owned(),
                        msg.service().to_owned(),
                        payload.bytes().to_vec(),
                        payload.name().map(str::to_owned),
                        serde_json::to_value(msg.evidence()).unwrap(),
                        payload.properties().to_vec(),
                    ));
                    if refused.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < refuse_first {
                        return Err(asx::Reject::new("not yet"));
                    }
                    Ok(())
                }
            },
        ),
    );
    received
}

async fn sender(pki: &Pki, loopback: &Loopback) -> (makod::as4_sender::BdewAs4Sender, As4Evidence) {
    sender_over(pki.makod(loopback, UnbekannteAbsender::NurKonfigurierte)).await
}

/// Deliver this exact outbox body and retain its verified AS4 signal in the originating store.
pub(super) async fn deliver_with_receipt(
    store: &SlateDbStore,
    msg: &mako_engine::outbox::OutboxMessage,
    parties: &makod::party_registry::MpIdRegistry,
) {
    let ca = TestCa::sm_pki();
    let rendered = makod::edifact_renderer::render_to_wire_bytes(msg, parties).unwrap();
    let from = ca.bdew_party_at(&rendered.sender_mp_id, OWN_URL);
    let to = ca.bdew_party_at(&rendered.receiver_mp_id, PARTNER_URL);
    let responder = ca
        .crl_signer("CCRL-S(Root)", KeyAlg::EcBrainpoolP256r1)
        .certificate();
    let network = Loopback::new();
    let client = |local: &TestParty, remote: &TestParty, url: &str| {
        asx::as4::As4::builder(asx::Profile::bdew())
            .local(local.local())
            .trust_anchor(ca.anchor())
            .crl_signer(responder.clone())
            .partner(remote.partner(url))
            .http_client(network.clone())
            .build()
            .unwrap()
    };
    let receiver = client(&to, &from, OWN_URL);
    network.mount(
        PARTNER_URL,
        receiver.inbound(
            asx::MemoryDedup::default(),
            |_: asx::Verified<asx::as4::UserMessage>| async { Ok(()) },
        ),
    );
    let signal = client(&from, &to, PARTNER_URL)
        .send(push(
            &to.partner(PARTNER_URL),
            rendered.bytes,
            &msg.message_id.to_string(),
        ))
        .await
        .unwrap();
    let user_message_id = signal.evidence().message_id();
    As4Evidence::new(store.clone(), msg.tenant_id)
        .record_delivery(
            msg,
            user_message_id,
            (&rendered.sender_mp_id, &rendered.receiver_mp_id),
            &signal,
        )
        .await
        .unwrap();
}

/// makod's AS4 sender over `clients`.
async fn sender_over(clients: As4Clients) -> (makod::as4_sender::BdewAs4Sender, As4Evidence) {
    let store = SlateDbStore::open_in_memory().await.unwrap();
    sender_with_parties(clients, store, registry())
}

fn sender_with_parties(
    clients: As4Clients,
    store: SlateDbStore,
    parties: Arc<makod::party_registry::MpIdRegistry>,
) -> (makod::as4_sender::BdewAs4Sender, As4Evidence) {
    let evidence = As4Evidence::new(store.clone(), mako_engine::ids::TenantId::from_tenant(OWN));
    let sender = makod::as4_sender::BdewAs4Sender::new(
        clients,
        evidence.clone(),
        malo_sender(&store),
        parties,
        None,
        Arc::new(edi_energy::Platform::with_all_profiles()),
    );
    (sender, evidence)
}

fn malo_sender(store: &SlateDbStore) -> makod::malo_ident_sender::MaloIdentSender {
    makod::malo_ident_sender::MaloIdentSender::new(
        makod::malo_cache::SlateDbMaloCache::new(store.clone(), mako_engine::ids::TenantId::new()),
        reqwest::Client::new(),
        std::collections::HashMap::new(),
        None,
        store.clone(),
        None,
    )
}

/// An APERAK acknowledgement from makod (NB) to the partner (LF), stamped as the
/// outbox worker stamps it.
fn aperak() -> mako_engine::outbox::OutboxMessage {
    let pending = mako_engine::outbox::PendingOutbox::aperak_anerkennung(OWN, PARTNER, "ORIGREF1");
    let mut msg =
        crate::support::outbox_message(&pending.message_type, &pending.recipient, pending.payload);
    msg.tenant_id = mako_engine::ids::TenantId::from_tenant(OWN);
    msg.first_attempt_at = Some(
        time::OffsetDateTime::now_utc()
            .replace_millisecond(0)
            .unwrap(),
    );
    msg
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outbound_message_is_delivered_with_its_receipt_evidence() {
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let received = mount_partner(&pki, &loopback, 0);
    use mako_engine::{
        faulty::{Faulty, Operation},
        outbox::OutboxStore as _,
    };
    let directory = tempfile::tempdir().unwrap();
    let open = || SlateDbStore::open_local(directory.path());
    let connect = |store| {
        sender_with_parties(
            pki.makod(&loopback, UnbekannteAbsender::NurKonfigurierte),
            store,
            registry(),
        )
    };
    let store = open().await.unwrap();
    let (sender, evidence) = connect(store.clone());
    let mut msg = aperak();
    let at = msg.first_attempt_at.take().unwrap();
    store.enqueue(std::slice::from_ref(&msg)).await.unwrap();
    msg.first_attempt_at = store
        .record_first_attempt(msg.message_id, at)
        .await
        .unwrap();
    assert_eq!(msg.first_attempt_at, Some(at));

    sender.send(&msg).await.expect("delivered and receipted");

    let got = received.0.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    let (id, service, bytes, name, _, _) = &got[0];
    assert_eq!(id, &format!("{}@as4.makod.test", msg.message_id));
    // BDEW AS4-Profil 1.2 Kap. 2.3.1.2.1: the Marktprozesse service.
    assert_eq!(service, "https://www.bdew.de/as4/communication/services/MP");
    assert!(
        bytes.starts_with(b"UNA") || bytes.starts_with(b"UNB"),
        "the Übertragungsdatei"
    );
    assert!(
        name.is_none(),
        "asx does not surface the part's file name inbound"
    );
    // The file name rides the part's Content-Disposition on the wire.
    let wire = loopback.last_request().expect("the request");
    let wire = String::from_utf8_lossy(wire.body());
    let expected = format!("filename=\"APERAK__{OWN}_{PARTNER}_");
    assert!(
        wire.contains(&expected),
        "Allgemeine Festlegungen V6.1d Kap. 2.12 file name on the payload part"
    );

    let record = evidence
        .outbound(&msg.message_id.to_string())
        .await
        .unwrap()
        .expect("the receipt evidence is kept");
    assert_eq!(record.message_id(), id);
    assert!(record.signal().is_some(), "the partner's signed receipt");

    // Lose the local acknowledgement after the signed receipt is durable.
    let faulty = Faulty::new(
        store.clone(),
        Operation::Acknowledge,
        std::num::NonZeroUsize::MIN,
    );
    assert!(matches!(
        faulty.acknowledge(msg.message_id).await,
        Err(EngineError::Outbox { .. })
    ));
    drop((faulty, sender, evidence));
    store.close_owned().await.unwrap();

    let reopened = open().await.unwrap();
    let (restarted, evidence) = connect(reopened.clone());
    // ERP notifications share the outbox with wire deliveries.
    let pending = reopened.pending_now(3).await.unwrap();
    assert_eq!(pending.len(), 2);
    let retry = pending
        .iter()
        .find(|entry| restarted.handles(entry))
        .unwrap();
    let notice = pending
        .iter()
        .find(|entry| !restarted.handles(entry))
        .unwrap();
    assert_eq!(notice.message_type.as_ref(), "MessageSent");
    assert_eq!(retry.message_id, msg.message_id);
    assert_eq!(retry.first_attempt_at, Some(at));
    restarted
        .send(retry)
        .await
        .expect("duplicate delivery is receipted");
    reopened.acknowledge(retry.message_id).await.unwrap();
    let remaining = reopened.pending_now(2).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].message_id, notice.message_id);
    let retained = evidence
        .outbound(&msg.message_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retained.record_id(), record.record_id());
    let legs = evidence
        .outbound_legs(&msg.message_id.to_string())
        .await
        .unwrap();
    assert_eq!(legs.len(), 2);
    assert!(
        legs.iter()
            .all(|leg| leg.outcome() == asx::AuditOutcome::Delivered
                && leg.receipt().and_then(|r| r.timestamp()).is_some())
    );
    assert_ne!(
        legs[0].receipt().unwrap().message_id(),
        legs[1].receipt().unwrap().message_id()
    );

    assert!(legs.iter().all(|leg| leg.message_id() == id));
    drop((restarted, evidence));
    reopened.close_owned().await.unwrap();
    assert_eq!(received.0.lock().unwrap().len(), 1);
}

/// Every attempt of one outbox entry is the same AS4 message: id, timestamp
/// and the digests the signature covers. The partner's first answer is a
/// retryable refusal (`EBMS:0202`), so the second attempt reaches its handler.
#[tokio::test(flavor = "multi_thread")]
async fn a_retry_resends_the_first_attempts_message_id_and_timestamp() {
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let received = mount_partner(&pki, &loopback, 1);
    let (sender, _) = sender(&pki, &loopback).await;
    let msg = aperak();

    let first = sender
        .send(&msg)
        .await
        .expect_err("the partner refuses once");
    assert!(
        matches!(first, EngineError::Transport { .. }),
        "a partner refusal is retryable: {first:?}"
    );
    sender.send(&msg).await.expect("the retry is delivered");

    let got = received.0.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "both attempts reached the partner");
    assert_eq!(got[0].0, got[1].0, "same eb:MessageId");
    let field = |i: usize, f: &str| got[i].4[f].clone();
    assert!(field(0, "message_timestamp").is_string());
    assert_eq!(
        field(0, "message_timestamp"),
        field(1, "message_timestamp"),
        "same eb:Timestamp"
    );
    assert_eq!(
        field(0, "references"),
        field(1, "references"),
        "same digests"
    );
}

/// A delivery whose receipt does not verify is not acknowledged: the outbox
/// keeps the entry and resends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_partner_refusal_is_retried_and_a_receipt_failure_is_not_acknowledged() {
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    mount_partner(&pki, &loopback, 0);
    let (sender, evidence) = sender(&pki, &loopback).await;
    // Corrupt every receipt the partner returns.
    loopback.intercept(|response| {
        let mut body = response.body().to_vec();
        if let Some(i) = body.windows(9).position(|w| w == b"Signature") {
            body[i + 20] ^= 0x01;
        }
        *response.body_mut() = body.into();
    });
    let msg = aperak();
    let err = sender
        .send(&msg)
        .await
        .expect_err("an unverifiable receipt is no delivery");
    assert!(matches!(err, EngineError::Transport { .. }), "{err:?}");
    assert!(
        evidence
            .outbound(&msg.message_id.to_string())
            .await
            .unwrap()
            .is_none(),
        "no evidence for an unverified receipt"
    );
}

// ── Inbound ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn each_local_recipient_claims_its_own_delivery() {
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let first = SlateDbDedup::new(
        store.as_inbox_store(),
        mako_engine::ids::TenantId::from_tenant(OWN),
        OWN,
    );
    let second = SlateDbDedup::new(
        store.as_inbox_store(),
        mako_engine::ids::TenantId::from_tenant(OWN),
        PARTNER,
    );
    let Claim::Claimed(token) = first.claim("transmission").await.unwrap() else {
        panic!("first receipt")
    };
    first.accept("transmission", &token).await.unwrap();
    assert!(matches!(
        first.claim("transmission").await.unwrap(),
        Claim::Duplicate
    ));
    assert!(matches!(
        second.claim("transmission").await.unwrap(),
        Claim::Claimed(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_notices_in_one_delivery_keep_their_deadlines_on_redelivery() {
    use mako_engine::{deadline::DeadlineStore as _, outbox::OutboxStore as _};

    let pki = Pki::new();
    let network = Loopback::new();
    let inbox = mount_inbox(&pki, &network, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &network);
    let destination = pki.own.partner(OWN_URL);
    let mut first_deadlines = std::collections::BTreeMap::new();

    for (delivery, members) in [
        ("A1", &[("1", "DOC1"), ("2", "DOC2")][..]),
        ("A2", &[("3", "DOC1")][..]),
        ("A2", &[("3", "DOC1")][..]),
    ] {
        let mut wire =
            format!("UNB+UNOC:3+{PARTNER}:500+{OWN_MSB}:500+261101:1200+{delivery}'").into_bytes();
        for &(unh, document) in members {
            wire.extend(
                edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
                    .sender(PARTNER)
                    .receiver(OWN_MSB)
                    .message_ref(unh)
                    .document_id(document)
                    .document_code("Z09")
                    .document_date("202611011200")
                    .pruefidentifikator(21029)
                    .vorgangsnummer("1")
                    .meldepunkt("DE0004096999000000000000000000009")
                    .status("Z19", "Z17")
                    .leistungsbeginn("20270101")
                    .serialize()
                    .unwrap(),
            );
        }
        wire.extend(format!("UNZ+{}+{delivery}'", members.len()).bytes());
        let receipt = partner
            .send(push(&destination, wire, delivery))
            .await
            .unwrap();
        assert_eq!(
            receipt.evidence().message_id(),
            format!("{delivery}@partner.test")
        );
        {
            let reasons = inbox.sink.reasons.lock().unwrap();
            assert!(reasons.is_empty(), "{reasons:?}");
        }
        let queued = inbox.store.pending_now(50).await.unwrap();
        assert!(
            queued
                .iter()
                .all(|entry| entry.message_type.as_ref() != "CONTRL")
        );
        let mut notices = std::collections::BTreeMap::new();
        for notice in queued
            .iter()
            .filter(|entry| entry.message_type.as_ref() == "ProcessInitiated")
        {
            let document = notice.payload["vorabinformation_ref"].as_str().unwrap();
            let deadlines = inbox
                .store
                .as_deadline_store()
                .for_stream(&notice.stream_id)
                .await
                .unwrap();
            let answer: Vec<_> = deadlines
                .iter()
                .filter(|d| d.label() == mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL)
                .collect();
            assert_eq!(answer.len(), 1);
            assert!(
                notices
                    .insert(
                        document.to_owned(),
                        (
                            notice.stream_id.clone(),
                            answer[0].deadline_id(),
                            answer[0].due_at()
                        )
                    )
                    .is_none()
            );
        }
        assert_eq!(
            notices.keys().map(String::as_str).collect::<Vec<_>>(),
            ["DOC1", "DOC2"]
        );
        assert_ne!(notices["DOC1"].0, notices["DOC2"].0);
        if delivery == "A1" {
            let first_receipt = time::OffsetDateTime::from(receipt.timestamp().unwrap());
            let due = mako_fristen::antwort::antwort_deadline(21029, first_receipt).unwrap();
            assert!(notices.values().all(|(_, _, at)| *at == due));
            first_deadlines = notices;
        } else {
            assert_eq!(notices, first_deadlines);
        }
        let mut acknowledgements: Vec<_> = queued
            .iter()
            .filter(|entry| entry.message_type.as_ref() == "APERAK")
            .map(|entry| entry.payload["orig_message_ref"].as_str().unwrap())
            .collect();
        acknowledgements.sort_unstable();
        assert_eq!(
            acknowledgements,
            if delivery == "A1" {
                &["1", "2"][..]
            } else {
                &["1", "2", "3"][..]
            }
        );
    }
}

#[tokio::test]
async fn a_fahrplan_test_retains_the_receipt_without_a_market_handoff() {
    use mako_engine::outbox::OutboxStore as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let receipt = partner
        .send(
            asx::as4::Message::ping(&pki.own.partner(OWN_URL))
                .service(mako_as4::Service::Fahrplan.uri())
                .message_id("connectivity@partner.test"),
        )
        .await
        .unwrap();
    assert!(receipt.is_nrr());
    let kept = As4Evidence::new(
        inbox.store.clone(),
        mako_engine::ids::TenantId::from_tenant(OWN),
    )
    .inbound(OWN)
    .await
    .unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].is_test());
    assert_eq!(kept[0].receipt().as_ref(), Some(&*receipt));
    assert!(inbox.store.pending_now(20).await.unwrap().is_empty());
}

/// A second transfer file must fail before any HTTP request.
#[tokio::test]
async fn bdew_rejects_a_second_transfer_file_before_sending() {
    let pki = Pki::new();
    let network = Loopback::new();
    let sender = pki.counterparty(&pki.partner, &network);
    let bytes = utilmd_55001(PARTNER, OWN);
    let two = push(&pki.own.partner(OWN_URL), bytes.clone(), "two-files").payload(
        asx::Payload::new(bytes, mako_as4::constants::PAYLOAD_MIME_TYPE),
    );
    let before = network.requests();
    let error = sender.send(two).await.expect_err("two transfer files");
    assert_eq!(error.kind(), asx::ErrorKind::Config);
    assert_eq!(network.requests(), before);
}

/// A correctly signed interchange from a pinned partner, addressed to us,
/// passes the UNB guards and spawns its process; the partner holds a verified
/// receipt.
#[tokio::test(flavor = "multi_thread")]
async fn an_interchange_from_a_configured_partner_is_routed() {
    use mako_engine::registry::ProcessRegistry as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    let receipt = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN),
            "m1",
        ))
        .await
        .expect("receipted");
    assert_eq!(receipt.evidence().message_id(), "m1@partner.test");
    assert_eq!(inbox.log.take(), ["claim", "accept"]);

    let found = inbox
        .store
        .as_process_registry()
        .lookup_correlated(mako_engine::ids::TenantId::from_tenant(OWN), "51238696781")
        .await
        .unwrap();
    assert!(
        found
            .iter()
            .any(|id| id.workflow_id.name.as_ref() == "gpke-supplier-change"),
        "the interchange spawned its process: {found:?}"
    );
    let kept = As4Evidence::new(
        inbox.store.clone(),
        mako_engine::ids::TenantId::from_tenant(OWN),
    )
    .inbound(OWN)
    .await
    .unwrap();
    assert_eq!(kept.len(), 1, "the inbound evidence is kept");

    let issued = kept[0]
        .signal()
        .expect("the inbox retains its signed receipt");
    assert_eq!(Some(issued), receipt.evidence().signal());
    assert_eq!(kept[0].partner(), PARTNER);
    assert_eq!(kept[0].message_id(), receipt.evidence().message_id());
    let stored = kept[0].receipt().unwrap();
    assert_eq!(stored.ref_to_message_id(), Some(kept[0].message_id()));
    assert_eq!(stored.references(), kept[0].references());
    assert!(stored.is_nrr());
    let audit = serde_json::to_value(&kept[0]).unwrap();
    assert_eq!(audit["service"], mako_as4::Service::Marktprozesse.uri());
    assert_eq!(
        audit["action"],
        "http://docs.oasis-open.org/ebxml-msg/as4/200902/action"
    );
    assert!(!kept[0].references().is_empty());
    assert_eq!(audit["references"], audit["signal"]["nrr"]);

    use mako_engine::outbox::OutboxStore as _;
    let queued = inbox.store.pending_now(20).await.unwrap();
    let signed_at = time::OffsetDateTime::from(receipt.timestamp().unwrap());
    assert!(
        !queued.is_empty(),
        "the routed Anmeldung enqueues its notifications"
    );
    let received: Vec<_> = queued
        .iter()
        .filter(|msg| msg.message_type.as_ref() == "MessageReceived")
        .collect();
    let [member] = received.as_slice() else {
        panic!("expected exactly one received wire notice")
    };
    let event = makod::erp_adapter::cloud_event_json(
        makod::erp_adapter::erp_event(member).unwrap().unwrap(),
    )
    .unwrap();
    assert_eq!(event["type"], mako_events::mako::MESSAGE_RECEIVED);
    assert_eq!(event["correlationid"], found[0].process_id.to_string());
    assert_eq!(event["data"]["from"], PARTNER);
    assert_eq!(event["data"]["to"], OWN);
    assert_eq!(event["data"]["check_id"], 55001);
    assert_eq!(
        event["subject"],
        format!("message/{}", event["data"]["reference"].as_str().unwrap())
    );
    assert!(queued.iter().all(|msg| msg.occurred_at == Some(signed_at)));
    let duplicate = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN),
            "m1",
        ))
        .await
        .expect("a duplicate is receipted");
    assert_ne!(Some(issued), duplicate.evidence().signal());
    assert_eq!(kept[0].outcome(), asx::AuditOutcome::Accepted);
    assert!(kept[0].handed_off_at().is_some());
    let local_receipt = kept[0].receipt().unwrap();
    assert_eq!(local_receipt.message_id(), receipt.message_id());
    assert_eq!(local_receipt.timestamp(), receipt.timestamp());
    let all = As4Evidence::new(
        inbox.store.clone(),
        mako_engine::ids::TenantId::from_tenant(OWN),
    )
    .inbound(OWN)
    .await
    .unwrap();
    assert!(
        As4Evidence::new(
            inbox.store.clone(),
            mako_engine::ids::TenantId::from_tenant("another-operator")
        )
        .inbound(OWN)
        .await
        .unwrap()
        .is_empty()
    );
    assert_eq!(all.len(), 2);
    assert!(all.contains(&kept[0]));
    let retry = all
        .iter()
        .find(|r| r.outcome() == asx::AuditOutcome::Duplicate)
        .unwrap();
    assert!(retry.handed_off_at().is_none());
    let retry_receipt = retry.receipt().unwrap();
    assert_ne!(retry_receipt.message_id(), local_receipt.message_id());
    assert_eq!(retry_receipt.message_id(), duplicate.message_id());
    assert_eq!(retry_receipt.timestamp(), duplicate.timestamp());
    assert_eq!(inbox.log.take(), ["claim"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unresolved_redispatch_assessment_records_one_review_and_accepts_a_corrected_report() {
    use super::e2e_unrouted_receivers::redispatch_wire;
    use mako_engine::{event_store::EventStore, ids::StreamId, registry::ProcessRegistry as _};
    use mako_redispatch::aktivierung::document_key;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let send = async |wire: String, id: &str| {
        partner
            .send(push(&pki.own.partner(OWN_URL), wire.into_bytes(), id))
            .await
            .unwrap();
    };
    send(
        redispatch_wire(13022, PARTNER, OWN, "SERIES", &[]),
        "series",
    )
    .await;
    let registry = inbox.store.as_process_registry();
    let tenant = mako_engine::ids::TenantId::from_tenant(OWN);
    let series = registry
        .lookup_correlated(tenant, &document_key(13022, PARTNER, OWN, "SERIES"))
        .await
        .unwrap();
    assert_eq!(series.len(), 1);
    let stream = StreamId::for_process(tenant, &series[0].process_id);
    let before = inbox.store.load(&stream).await.unwrap().len();
    let unresolved = redispatch_wire(21038, PARTNER, OWN, "ASSESS", &["SERIES", "UNKNOWN"]);
    send(unresolved.clone(), "unmatched").await;
    send(unresolved, "unmatched").await;
    let review = inbox.store.list_dead_letters(10).await.unwrap();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].reason_code.as_deref(), Some("process_not_found"));
    assert_eq!(inbox.store.load(&stream).await.unwrap().len(), before);
    let assessment = document_key(21038, PARTNER, OWN, "ASSESS");
    assert!(
        registry
            .lookup_correlated(tenant, &assessment)
            .await
            .unwrap()
            .is_empty()
    );
    send(
        redispatch_wire(21038, PARTNER, OWN, "ASSESS", &["SERIES"]),
        "corrected",
    )
    .await;
    assert_eq!(
        registry
            .lookup_correlated(tenant, &assessment)
            .await
            .unwrap()[0]
            .process_id,
        series[0].process_id
    );
    assert_eq!(inbox.store.load(&stream).await.unwrap().len(), before + 1);
}

/// A retry after the workflow commit can reconstruct the first receipt and committed member.
#[tokio::test(flavor = "multi_thread")]
async fn an_unsettled_claim_keeps_the_committed_receipt_and_workflow() {
    use mako_engine::outbox::OutboxStore as _;
    use mako_engine::store_slatedb::KvNamespace;

    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let message = push(
        &pki.own.partner(OWN_URL),
        utilmd_55001(PARTNER, OWN),
        "settlement",
    );
    inbox
        .lose_settlement
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(partner.send(message.clone()).await.is_err());
    let evidence = As4Evidence::new(
        inbox.store.clone(),
        mako_engine::ids::TenantId::from_tenant(OWN),
    );
    let first = evidence.inbound(OWN).await.unwrap().pop().unwrap();
    let signed_at = time::OffsetDateTime::from(first.receipt().unwrap().timestamp().unwrap());
    let queued = inbox.store.pending_now(20).await.unwrap();
    assert!(!queued.is_empty());
    assert!(queued.iter().all(|m| m.occurred_at == Some(signed_at)));

    use mako_engine::event_store::EventStore as _;
    let stream = &queued[0].stream_id;
    let history = inbox.store.load(stream).await.unwrap();
    let member = format!("as4:{}:0", first.record_id());
    assert!(!history.is_empty());
    assert!(
        history.iter().all(|e| e.received_at == Some(signed_at)
            && e.receipt_key.as_deref() == Some(member.as_str()))
    );

    // The workflow commit survives interruption before the per-member bookkeeping write.
    inbox
        .store
        .kv_delete(
            KvNamespace::new("as4ev/"),
            &format!(
                "{}/done/{}/0",
                mako_engine::ids::TenantId::from_tenant(OWN),
                first.record_id()
            ),
        )
        .await
        .unwrap();
    let retry = partner.send(message.clone()).await.unwrap();
    assert_ne!(retry.message_id(), first.receipt().unwrap().message_id());
    let after = inbox.store.pending_now(20).await.unwrap();
    assert_eq!(
        after.iter().map(|m| m.message_id).collect::<Vec<_>>(),
        queued.iter().map(|m| m.message_id).collect::<Vec<_>>()
    );
    assert_eq!(evidence.inbound(OWN).await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn redispatch_receipt_binds_the_xml_parties_and_preserves_the_first_market_instant() {
    use mako_engine::{event_store::EventStore as _, registry::ProcessRegistry as _};
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let doc = super::e2e_redispatch_eiv::plan("PRSM11");
    let addressed = doc
        .replace("9900000000003", PARTNER)
        .replace("9900000000010", OWN);
    for (wire, id) in [
        (doc, "foreign-sender"),
        (addressed.replace(OWN, STRANGER), "foreign-recipient"),
    ] {
        assert!(
            partner
                .send(push(&pki.own.partner(OWN_URL), wire.into_bytes(), id))
                .await
                .is_err()
        );
    }
    let message = push(
        &pki.own.partner(OWN_URL),
        addressed.into_bytes(),
        "xml-receipt",
    );
    inbox
        .lose_settlement
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(partner.send(message.clone()).await.is_err());
    let tenant = mako_engine::ids::TenantId::from_tenant(OWN);
    let evidence = As4Evidence::new(inbox.store.clone(), tenant);
    let first = evidence
        .inbound(OWN)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.outcome() == asx::AuditOutcome::Accepted)
        .unwrap();
    let signed = time::OffsetDateTime::from(first.receipt().unwrap().timestamp().unwrap());
    let key = format!("as4:{}:0", first.record_id());
    let subjects = inbox
        .store
        .as_process_registry()
        .lookup_correlated(tenant, &key)
        .await
        .unwrap();
    let [subject] = subjects.as_slice() else {
        panic!("received XML must identify one process: {subjects:?}");
    };
    let history = inbox.store.load(subject.stream_id()).await.unwrap();
    assert!(!history.is_empty());
    assert!(
        history
            .iter()
            .all(|e| e.received_at == Some(signed) && e.receipt_key.as_deref() == Some(&key))
    );
    partner.send(message).await.unwrap();
    let after = inbox.store.load(subject.stream_id()).await.unwrap();
    assert_eq!(after.len(), history.len());

    let revised = super::e2e_redispatch_eiv::plan("PRSM12")
        .replace("9900000000003", PARTNER)
        .replace("9900000000010", OWN);
    partner
        .send(push(
            &pki.own.partner(OWN_URL),
            revised.into_bytes(),
            "xml-revised",
        ))
        .await
        .unwrap();
    let proof = evidence
        .inbound(OWN)
        .await
        .unwrap()
        .into_iter()
        .find(|r| {
            r.message_id().contains("xml-revised") && r.outcome() == asx::AuditOutcome::Accepted
        })
        .expect("revised document receipt");
    let new_key = format!("as4:{}:0", proof.record_id());
    assert_ne!(new_key, key);
    let at = time::OffsetDateTime::from(proof.receipt().unwrap().timestamp().unwrap());
    assert!(at > signed);
    let streams = inbox
        .store
        .as_process_registry()
        .lookup_correlated(tenant, &new_key)
        .await
        .unwrap();
    let [revised] = streams.as_slice() else {
        panic!("one revised process")
    };
    let events = inbox.store.load(revised.stream_id()).await.unwrap();
    assert!(
        events.iter().any(
            |e| e.received_at == Some(at) && e.receipt_key.as_deref() == Some(new_key.as_str())
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_orphan_xml_acknowledgement_has_one_review_after_redelivery() {
    use redispatch_xml::documents::acknowledgement::AckReceivingDocType;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let doc = super::e2e_redispatch_eiv::quittung(
        "ACK-ABSENT",
        "ABSENT",
        AckReceivingDocType::DayAheadPlan,
        true,
    )
    .replace("9900000000010", PARTNER)
    .replace("9900000000003", OWN)
    .replace(r#"<ReceiverRole v="A27"/>"#, r#"<ReceiverRole v="A18"/>"#);
    let message = push(&pki.own.partner(OWN_URL), doc.into_bytes(), "unmatched-xml");
    inbox
        .lose_settlement
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(partner.send(message.clone()).await.is_err());
    partner.send(message).await.unwrap();
    let held = inbox.store.list_dead_letters(10).await.unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].reason_code.as_deref(), Some("process_not_found"));
}

/// A refused message is durably dead-lettered before its claim is
/// settled, and the refusal is permanent (`EBMS:0004`) — the sender does not
/// retransmit a message that is recorded and could never pass. An interchange
/// addressed to a foreign MP-ID (Allgemeine Festlegungen V6.1d Kap. 2.13) is one.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_dead_lettered_before_the_claim_is_released_for_good() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    let err = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, STRANGER),
            "m2",
        ))
        .await
        .expect_err("refused");
    assert_eq!(err.kind(), asx::ErrorKind::PartnerError);
    assert_eq!(err.ebms_code(), Some("EBMS:0004"));
    assert!(!err.is_retryable(), "a permanent refusal is not retried");
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "abandon"]);
    assert!(
        inbox.sink.reasons.lock().unwrap()[0].contains("foreign MP-ID"),
        "the dead letter names the refusal"
    );
}

/// A refusal whose dead letter cannot be written leaves no record, so it is
/// retryable (`EBMS:0202`) and the retransmission is processed again.
#[tokio::test(flavor = "multi_thread")]
async fn an_unrecorded_refusal_is_retryable() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let message = || {
        push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, STRANGER),
            "m3",
        )
    };

    inbox
        .fail_dead_letters
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let err = partner.send(message()).await.expect_err("refused");
    assert_eq!(err.ebms_code(), Some("EBMS:0202"));
    assert!(err.is_retryable());
    assert_eq!(inbox.log.take(), ["claim", "dead_letter_failed", "abandon"]);

    inbox
        .fail_dead_letters
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let err = partner.send(message()).await.expect_err("refused again");
    assert_eq!(err.ebms_code(), Some("EBMS:0004"));
    assert_eq!(
        inbox.log.take(),
        ["claim", "dead_letter", "abandon"],
        "the retransmission is processed as first-seen and now recorded"
    );
}

/// An interchange that is accepted while a message in it is dead-lettered
/// (unroutable here: no workflow serves it) settles its claim only after the
/// dead letter is written.
#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_interchange_settles_after_its_dead_letters() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN),
            "m4",
        ))
        .await
        .expect("the interchange is receipted");
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "accept"]);
}

/// `[policy.as4] unbekannte_absender = "nur_konfigurierte"` (the default):
/// a sender whose SM-PKI certificate carries its MP-ID, but who is not a
/// configured partner, is refused before dispatch, retryably.
#[tokio::test(flavor = "multi_thread")]
async fn an_unconfigured_sender_is_refused_under_nur_konfigurierte() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let stranger = pki.counterparty(&pki.stranger, &loopback);

    let err = stranger
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(STRANGER, OWN),
            "m5",
        ))
        .await
        .expect_err("not a configured partner");
    assert_eq!(err.ebms_code(), Some("EBMS:0202"));
    assert_eq!(
        inbox.log.take(),
        ["claim", "abandon"],
        "nothing dispatched, nothing recorded"
    );
}

/// `bdew_ou_zulassen` (BDEW AS4-Profil 1.2 Kap. 2.3.2): the same sender is served.
#[tokio::test(flavor = "multi_thread")]
async fn an_unconfigured_sender_is_served_under_bdew_ou_zulassen() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::BdewOuZulassen, false).await;
    let stranger = pki.counterparty(&pki.stranger, &loopback);

    stranger
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(STRANGER, OWN),
            "m6",
        ))
        .await
        .expect("served and receipted");
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "accept"]);
}

/// A request whose signed bytes were altered in transit is refused
/// `EBMS:0101` before any claim is taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_request_is_refused_ebms_0101() {
    use tower::Service as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN),
            "m7",
        ))
        .await
        .expect("the original is receipted");
    inbox.log.take();
    let original = loopback.last_request().expect("the request");

    // Change one character of the signed eb:MessageId and resend the bytes.
    let body = String::from_utf8_lossy(original.body())
        .replacen("m7@partner.test", "m8@partner.test", 1)
        .into_bytes();
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(OWN_URL)
        .body(http_body_util::Full::new(axum::body::Bytes::from(body)))
        .unwrap();
    *request.headers_mut() = original.headers().clone();

    let mut inbound = {
        let clients = pki.makod(&loopback, UnbekannteAbsender::NurKonfigurierte);
        let state = Arc::new(makod::edifact_api::EdifactApiState {
            platform: Arc::new(edi_energy::Platform::with_all_profiles()),
            pid_router: mako_engine::pid_router::PidRouter::new(),
            mp_id_registry: registry(),
            cedar: Arc::new(makod::cedar_authz::CedarAuthorizer::unauthenticated().unwrap()),
            max_body_bytes: 64 << 20,
            partner_store: None,
            tenant_id: mako_engine::ids::TenantId::from_tenant(OWN),
            dl_sink: Arc::clone(&inbox.sink) as Arc<dyn DeadLetterSink>,
            dispatcher: None,
            contrl_ack: None,
        });
        as4_ingest::inbound(
            RecordingDedup {
                lose_settlement: Arc::clone(&inbox.lose_settlement),
                inner: SlateDbDedup::new(
                    inbox.store.as_inbox_store(),
                    mako_engine::ids::TenantId::from_tenant(OWN),
                    OWN,
                ),
                log: Arc::clone(&inbox.log.0),
            },
            Arc::new(BdewAs4IngestHandler::new(
                state,
                OWN,
                clients.clone(),
                As4Evidence::new(
                    inbox.store.clone(),
                    mako_engine::ids::TenantId::from_tenant(OWN),
                ),
            )),
        )
        .unwrap()
        .unwrap()
    };
    let response = inbound.call(request).await.unwrap();
    assert_eq!(response.status(), 400);
    let body = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert!(
        String::from_utf8_lossy(&body).contains("EBMS:0101"),
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        inbox.log.take().is_empty(),
        "no claim for an unverified message"
    );
}

// ── The interchange envelope ──────────────────────────────────────────────────

/// A combined-role instance holds several MP-IDs, and an interchange addressed
/// to any of them passes the recipient guard (`UNB` DE0010) on any of its
/// inboxes — refused only for an MP-ID it does not hold.
#[tokio::test(flavor = "multi_thread")]
async fn an_interchange_to_another_own_mp_id_passes_the_recipient_guard() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN_MSB),
            "e1",
        ))
        .await
        .expect("addressed to an own MP-ID: receipted");
    // Unroutable here (no workflow is registered), so dead-lettered as such —
    // not as misaddressed.
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "accept"]);
    let reasons = inbox.sink.reasons.lock().unwrap();
    assert!(
        reasons.iter().all(|r| !r.contains("foreign MP-ID")),
        "{reasons:?}"
    );
}

/// A payload whose `UNB` does not parse skips every envelope guard — so it
/// must still end in a dead letter and a permanent refusal, never a receipt
/// with nothing recorded.
#[tokio::test(flavor = "multi_thread")]
async fn an_unparseable_interchange_is_dead_lettered() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    let err = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            b"UNA:+.? 'UNB+broken'".to_vec(),
            "e2",
        ))
        .await
        .expect_err("refused");
    assert_eq!(err.ebms_code(), Some("EBMS:0004"));
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "abandon"]);
}

/// The authenticated partner presents an interchange whose `UNB` DE0004 names
/// another market participant: refused and dead-lettered (Allgemeine
/// Festlegungen 6.1d Kap. 2.13).
#[tokio::test(flavor = "multi_thread")]
async fn an_interchange_under_another_sender_is_refused() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    let err = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(STRANGER, OWN),
            "e3",
        ))
        .await
        .expect_err("refused");
    assert_eq!(err.ebms_code(), Some("EBMS:0004"));
    assert!(!err.is_retryable());
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "abandon"]);
    assert!(
        inbox.sink.reasons.lock().unwrap()[0].contains("UNB DE0004"),
        "the dead letter names the refusal"
    );
}

/// `[[as4.partner]] de0004_ausnahme` naming the represented MP-ID admits the
/// same interchange — and only for the partner it is configured on.
#[tokio::test(flavor = "multi_thread")]
async fn a_named_de0004_ausnahme_admits_the_represented_sender() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let clients = pki.makod_with(
        &loopback,
        UnbekannteAbsender::NurKonfigurierte,
        [(PARTNER.to_owned(), [STRANGER.to_owned()].into())].into(),
    );
    assert!(clients.binds_interchange_sender(PARTNER, STRANGER));
    assert!(!clients.binds_interchange_sender(STRANGER, PARTNER));
    let inbox = mount_inbox_with(clients, &loopback, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);

    partner
        .send(push(
            &pki.own.partner(OWN_URL),
            utilmd_55001(STRANGER, OWN),
            "e4",
        ))
        .await
        .expect("admitted by the named escape");
    assert_eq!(inbox.log.take(), ["claim", "dead_letter", "accept"]);
    let reasons = inbox.sink.reasons.lock().unwrap();
    assert!(
        reasons.iter().all(|r| !r.contains("UNB DE0004")),
        "{reasons:?}"
    );
}

// ── Rotation ──────────────────────────────────────────────────────────────────

/// The request a partner sends to `party`'s inbox: captured by mounting an
/// inbox of `party` alone and sending once.
async fn captured_request(
    pki: &Pki,
    party: &TestParty,
    id: &str,
) -> axum::http::Request<http_body_util::Full<axum::body::Bytes>> {
    let loopback = Loopback::new();
    let clients = As4Clients::build_with_http(
        pki.setup(
            party,
            UnbekannteAbsender::NurKonfigurierte,
            Default::default(),
        ),
        loopback.clone(),
    )
    .unwrap();
    let _inbox = mount_inbox_with(clients, &loopback, false).await;
    pki.counterparty_of(&pki.partner, party, &loopback)
        .send(push(
            &party.partner(OWN_URL),
            utilmd_55001(PARTNER, OWN),
            id,
        ))
        .await
        .expect("the capturing inbox receipts it");
    let original = loopback.last_request().expect("the request");
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(OWN_URL)
        .body(http_body_util::Full::new(axum::body::Bytes::from(
            original.body().to_vec(),
        )))
        .unwrap();
    *request.headers_mut() = original.headers().clone();
    request
}

/// New key material is put into use while makod runs: after
/// `As4Clients::rotate`, the same inbox serves messages encrypted to the new
/// certificate, and — inside the overlap of Regelungen zum Übertragungsweg für
/// AS4 2.6 Kap. 5.3 — still those encrypted to the replaced one.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotated_identity_serves_without_a_restart() {
    use tower::Service as _;
    let pki = Pki::new();
    let neu = pki.ca.bdew_party_at(OWN, OWN_URL);
    let loopback = Loopback::new();
    let clients = pki.makod(&loopback, UnbekannteAbsender::NurKonfigurierte);
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let state = Arc::new(makod::edifact_api::EdifactApiState {
        platform: Arc::new(edi_energy::Platform::with_all_profiles()),
        pid_router: mako_engine::pid_router::PidRouter::new(),
        mp_id_registry: registry(),
        cedar: Arc::new(makod::cedar_authz::CedarAuthorizer::unauthenticated().unwrap()),
        max_body_bytes: 64 << 20,
        partner_store: None,
        tenant_id: mako_engine::ids::TenantId::from_tenant(OWN),
        dl_sink: Arc::new(RecordingSink {
            log: Log::default(),
            fail: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reasons: Mutex::new(Vec::new()),
        }),
        dispatcher: None,
        contrl_ack: None,
    });
    let mut inbox = as4_ingest::RotatingInbound::new(
        SlateDbDedup::new(
            store.as_inbox_store(),
            mako_engine::ids::TenantId::from_tenant(OWN),
            OWN,
        ),
        Arc::new(BdewAs4IngestHandler::new(
            state,
            OWN,
            clients.clone(),
            As4Evidence::new(store.clone(), mako_engine::ids::TenantId::from_tenant(OWN)),
        )),
    );

    // Before: only the current certificate's messages are readable.
    let an_neu = captured_request(&pki, &neu, "r1").await;
    let status = inbox.call(an_neu).await.unwrap().status();
    assert_ne!(
        status, 200,
        "a message for key material not yet in use is refused"
    );
    assert_eq!(clients.generation(), 0);

    // The rotation, mid-run.
    let rotated = clients
        .rotate(
            pki.setup(
                &neu,
                UnbekannteAbsender::NurKonfigurierte,
                Default::default(),
            ),
            time::OffsetDateTime::now_utc(),
        )
        .expect("the new identity builds");
    assert!(rotated);
    assert_eq!(clients.generation(), 1);
    assert!(
        !clients
            .rotate(
                pki.setup(
                    &neu,
                    UnbekannteAbsender::NurKonfigurierte,
                    Default::default()
                ),
                time::OffsetDateTime::now_utc(),
            )
            .unwrap(),
        "unchanged key material is no rotation"
    );

    let an_neu = captured_request(&pki, &neu, "r2").await;
    assert_eq!(inbox.call(an_neu).await.unwrap().status(), 200);
    let an_alt = captured_request(&pki, &pki.own, "r3").await;
    assert_eq!(
        inbox.call(an_alt).await.unwrap().status(),
        200,
        "the replaced encryption key still decrypts inside the overlap"
    );
}

/// A new certificate over the current encryption key is a renewal, which the
/// SM-PKI forbids: the rotation keeps the replaced certificate beside it,
/// `build()` refuses the pair, and the running clients stay.
#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_over_the_current_key_is_refused_and_the_clients_stay() {
    use asx::testkit::pki::{IssueOptions, Nid};
    let pki = Pki::new();
    let loopback = Loopback::new();
    let clients = pki.makod(&loopback, UnbekannteAbsender::NurKonfigurierte);
    let mut renewed = pki.own.clone();
    renewed.encryption = pki.ca.issue_with_options(
        "enc renewed",
        KeyAlg::EcBrainpoolP256r1,
        IssueOptions {
            subject: vec![(Nid::ORGANIZATIONALUNITNAME, OWN.to_owned())],
            uri_sans: vec![OWN_URL.to_owned()],
            key_pem: Some(pki.own.encryption.key_pem.clone()),
            ..IssueOptions::default()
        },
    );
    assert_ne!(
        renewed.encryption.certificate(),
        pki.own.encryption.certificate(),
        "a second certificate"
    );
    let err = clients
        .rotate(
            pki.setup(
                &renewed,
                UnbekannteAbsender::NurKonfigurierte,
                Default::default(),
            ),
            time::OffsetDateTime::now_utc(),
        )
        .expect_err("a renewal does not build");
    let err = format!("{err:#}");
    assert!(err.contains("certify one key"), "{err}");
    assert_eq!(clients.generation(), 0, "the running clients stay");
}

// ── Part properties and limits ────────────────────────────────────────────────

/// Regelungen zum Übertragungsweg für AS4 2.6, Kap. 6 (S. 7): every outbound
/// Übertragungsdatei carries `BDEWDocumentType` (UNH DE0065),
/// `BDEWDocumentDate` (`YYYY-MM-DD`) and `BDEWDocumentNo` (UNB DE0020); an
/// APERAK has no DE0026, so no `BDEWApplicationReference`, and none of the
/// three unused properties is sent.
#[tokio::test(flavor = "multi_thread")]
async fn the_part_properties_travel_with_the_message() {
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let loopback = Loopback::new();
    let received = mount_partner(&pki, &loopback, 0);
    let (sender, _) = sender(&pki, &loopback).await;

    sender.send(&aperak()).await.expect("delivered");

    let got = received.0.lock().unwrap().clone();
    let (_, _, bytes, _, _, properties) = &got[0];
    let names: Vec<&str> = properties.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["BDEWDocumentType", "BDEWDocumentDate", "BDEWDocumentNo"]
    );
    let value = |name: &str| {
        properties
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(value("BDEWDocumentType"), "APERAK");
    let date = value("BDEWDocumentDate");
    assert!(
        date.len() == 10 && date.as_bytes()[4] == b'-' && date.as_bytes()[7] == b'-',
        "YYYY-MM-DD: {date}"
    );
    let text = String::from_utf8_lossy(bytes);
    let unz = text.rsplit("UNZ+").next().unwrap();
    assert!(
        unz.contains(&format!("+{}'", value("BDEWDocumentNo"))),
        "BDEWDocumentNo is the Datenaustauschreferenz UNZ repeats: {unz}"
    );
}

/// Inbound gzip expands to at most `MAX_MESSAGE_BYTES` for the whole
/// message; a payload decompressing beyond it is refused with `EBMS:0303`
/// before anything reaches the handler.
#[tokio::test(flavor = "multi_thread")]
async fn an_expansion_beyond_the_message_limit_is_refused_ebms_0303() {
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, false).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let limit = usize::try_from(mako_as4::constants::MAX_MESSAGE_BYTES).unwrap();

    let err = partner
        .send(push(
            &pki.own.partner(OWN_URL),
            vec![b'A'; limit + 1],
            "big",
        ))
        .await
        .expect_err("an expansion beyond the limit is refused");

    assert_eq!(err.ebms_code(), Some("EBMS:0303"), "{err}");
    assert!(inbox.log.take().is_empty(), "nothing was claimed");
}

// ── Mutual TLS ────────────────────────────────────────────────────────────────

/// makod's clients reaching `msh` by its pinned address, the test CAs' CRLs
/// at the MSH's CRL listener.
fn over_tls(pki: &Pki, msh: &asx::testkit::tls::TlsMsh) -> As4Clients {
    As4Clients::build_with_resolve(
        pki.setup(
            &pki.own,
            UnbekannteAbsender::NurKonfigurierte,
            Default::default(),
        ),
        vec![
            (msh.host().to_owned(), msh.addr()),
            (asx::testkit::pki::CRL_HOST.to_owned(), msh.crl_addr()),
        ],
    )
    .expect("makod's clients build")
}

/// The partner's inbox, accepting every message.
fn partner_inbound(pki: &Pki) -> asx::Inbound {
    pki.counterparty(&pki.partner, &Loopback::new()).inbound(
        asx::MemoryDedup::default(),
        |_msg: asx::Verified<asx::as4::UserMessage>| async { Ok(()) },
    )
}

/// `[party.as4] tls_cert_pem_file` / `tls_key_pem_file` reach the handshake:
/// a send to an MSH that requires a client certificate (BDEW AS4-Profil 1.2
/// Kap. 2.2.6.1) succeeds, the certificate it saw is the party's TLS
/// certificate, and SNI names the endpoint's host (Regelungen zum
/// Übertragungsweg für AS4 2.6, Kap. 3).
#[tokio::test(flavor = "multi_thread")]
async fn the_tls_identity_reaches_the_handshake() {
    use asx::testkit::tls::TlsMsh;
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let msh = TlsMsh::start(&pki.partner, &pki.ca, partner_inbound(&pki)).await;
    assert_eq!(msh.url(), PARTNER_URL);
    let (sender, evidence) = sender_over(over_tls(&pki, &msh)).await;
    let msg = aperak();

    sender.send(&msg).await.expect("delivered over mutual TLS");

    let chains = msh.client_certificates();
    assert!(!chains.is_empty(), "a handshake completed");
    assert_eq!(chains[0][0], pki.own.tls.certificate());
    assert_eq!(msh.server_names()[0].as_deref(), Some("partner.test"));
    assert!(
        evidence
            .outbound(&msg.message_id.to_string())
            .await
            .unwrap()
            .is_some(),
        "the receipt came back over the connection"
    );
}

/// A server whose certificate does not chain to the SM-PKI root is refused
/// in the handshake: `asx` reports `ErrorKind::Transport` with nothing
/// written, and makod keeps the entry for the outbox to retry.
#[tokio::test(flavor = "multi_thread")]
async fn a_tls_refusal_is_a_retryable_transport_error() {
    use asx::testkit::tls::TlsMsh;
    use mako_engine::builder::As4Sender as _;
    let pki = Pki::new();
    let foreign = TestCa::sm_pki().bdew_party_at(PARTNER, PARTNER_URL);
    let msh = TlsMsh::start(&foreign, &pki.ca, partner_inbound(&pki)).await;
    let clients = over_tls(&pki, &msh);

    let partner = clients.partners().deliverable(PARTNER).cloned().unwrap();
    let err = clients
        .client(OWN)
        .unwrap()
        .send(push(&partner, b"UNA:+.? 'UNB'".to_vec(), "t1"))
        .await
        .expect_err("the server is outside the trust anchor");
    assert_eq!(err.kind(), asx::ErrorKind::Transport, "{err}");

    let (sender, _) = sender_over(clients).await;
    let err = sender
        .send(&aperak())
        .await
        .expect_err("the server is outside the trust anchor");
    assert!(
        matches!(err, EngineError::Transport { .. }) && err.is_transient(),
        "a TLS refusal is retried: {err:?}"
    );
    assert_eq!(msh.requests(), 0, "nothing was written");
}

/// A linked notice retains the first signed positive leg at its own Anmeldung.
#[tokio::test]
async fn a_signed_lieferbeginn_notice_belongs_to_its_exact_parent_and_first_receipt() {
    use mako_engine::builder::As4Sender as _;
    use mako_engine::envelope::Akteur;
    use mako_engine::ids::TenantId;
    use mako_engine::outbox::OutboxStore as _;
    use makod::as4_evidence::DeliveryKind;
    let pki = Pki::new();
    let transport = Loopback::new();
    let received = mount_partner(&pki, &transport, 1);
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let (sender, evidence) = sender_with_parties(
        pki.makod(&transport, UnbekannteAbsender::NurKonfigurierte),
        store.clone(),
        registry(),
    );
    let mut state = super::erp_response_dispatch::state_over(store.clone(), &["NB"]);
    state.marktd_client = Some(std::sync::Arc::new(crate::support::stub_marktd(None).await));
    state.tenant_id = TenantId::from_tenant(OWN);
    let malo = "51238696012";
    let parent =
        super::erp_response_dispatch::spawn_supplier_change(&store, state.tenant_id, malo, 55_001)
            .await;
    Box::pin(makod::commands_api::dispatch_command(
        &state, Akteur::System, "gpke.lieferbeginn.bestaetigen",
        &serde_json::json!({
            "malo_id": malo, "process_id": parent, "antwort_code": "A51", "antwort_codeliste": "E_0623",
        }),
    )).await.unwrap();
    let confirmation = store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.process_id == parent && m.message_type.as_ref() == "UTILMD")
        .unwrap();
    let mut msg = crate::support::outbox_message(
        "UTILMD",
        PARTNER,
        serde_json::json!({
            "pid": 55037, "document_code": "E02", "sender": OWN, "receiver": PARTNER,
            "malo": "51238696012", "lokationstyp": "Z16", "transaktionsgrund": "ZC8",
            "process_date": "20261101", "anmeldung_process_id": parent,
        }),
    );
    msg.workflow_name = "gpke-beendigung-zuordnung".into();
    msg.tenant_id = TenantId::from_tenant(OWN);
    msg.first_attempt_at = Some(time::OffsetDateTime::now_utc());

    let endpoint = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = endpoint.local_addr().unwrap();
    let (sent, mut posted) = tokio::sync::mpsc::unbounded_channel();
    let receiver = axum::Router::new().route(
        "/",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let sent = sent.clone();
                async move {
                    let trace = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
                    assert_eq!(headers["traceparent"], trace);
                    let ce = mako_service::webhook::decode_event(OWN, &body).unwrap();
                    assert_eq!(ce["source"], mako_service::cloudevent::engine_source(OWN));
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["traceparent"],
                        trace
                    );
                    for key in ["current", "previous"] {
                        mako_service::webhook::verify_configured_request(
                            Some(key),
                            &headers,
                            &body,
                        )
                        .unwrap();
                    }
                    sent.send(()).unwrap();
                }
            },
        ),
    );
    tokio::spawn(async move { axum::serve(endpoint, receiver).await.unwrap() });
    let relay = makod::as4_sender::WebhookEdifactSender::new(
        format!("http://{addr}/"),
        registry(),
        reqwest::Client::new(),
        malo_sender(&store),
        mako_service::webhook::SigningKeys::new("current", Some(("previous", i64::MAX))).unwrap(),
        evidence.clone(),
    );
    msg.trace_context = Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into());
    let mut standalone = msg.clone();
    standalone.workflow_name = "gpke-zuordnungsmeldung".into();
    standalone
        .payload
        .as_object_mut()
        .unwrap()
        .remove("anmeldung_process_id");
    assert!(sender.send(&standalone).await.is_err());
    assert!(relay.send(&standalone).await.is_err());
    let mut malformed = msg.clone();
    malformed.payload["anmeldung_process_id"] = "bad-id".into();
    assert!(sender.send(&malformed).await.is_err());
    assert!(relay.send(&malformed).await.is_err());
    assert!(relay.send(&msg).await.is_err());
    assert!(posted.try_recv().is_err());
    standalone.payload["transaktionsgrund"] = "ZD9".into();
    let mut foreign = standalone.clone();
    foreign.tenant_id = TenantId::from_tenant("foreign");
    for err in [
        sender.send(&foreign).await.unwrap_err(),
        relay.send(&foreign).await.unwrap_err(),
    ] {
        assert!(err.to_string().contains("outbox tenant mismatch"));
    }
    assert!(posted.try_recv().is_err());
    relay.send(&standalone).await.unwrap();
    assert_eq!(posted.try_recv(), Ok(()));

    let local =
        super::e2e_loopback::local_sender(&store, &Arc::new(super::e2e_loopback::viu_registry()));
    local.send(&msg).await.unwrap();
    let local_leg = evidence.delivery_leg(parent, 55037).await.unwrap().unwrap();
    assert_eq!(local_leg.kind, DeliveryKind::Local);
    let pending = sender.send(&msg).await.unwrap_err();
    assert!(
        pending
            .to_string()
            .contains("awaits its signed confirmation receipt"),
        "{pending}"
    );
    assert!(received.0.lock().unwrap().is_empty());
    deliver_with_receipt(&store, &confirmation, &state.parties).await;
    relay.send(&msg).await.unwrap();
    assert_eq!(posted.try_recv(), Ok(()));
    assert!(sender.send(&msg).await.is_err()); // partner withholds the first signal
    assert_eq!(
        evidence.delivery_leg(parent, 55037).await.unwrap(),
        Some(local_leg)
    );
    sender.send(&msg).await.unwrap();
    let leg = evidence.delivery_leg(parent, 55037).await.unwrap().unwrap();
    let signed = evidence
        .outbound(&msg.message_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signed.outcome(), asx::AuditOutcome::Delivered);
    assert_eq!(leg.kind, DeliveryKind::SignedAs4);
    assert_eq!(leg.recipient, PARTNER);
    assert_eq!(leg.outbox_id, msg.message_id);
    assert_eq!(leg.cause_event_id, msg.causation_event_id);
    assert_eq!(
        Some(leg.message_id.as_str()),
        received
            .0
            .lock()
            .unwrap()
            .first()
            .map(|delivery| delivery.0.as_str())
    );
    let receipt = signed.receipt().unwrap();
    assert_eq!(leg.receipt_id.as_deref(), receipt.message_id());
    assert_eq!(
        leg.received_at,
        time::OffsetDateTime::from(receipt.timestamp().unwrap())
    );
    assert!(
        evidence
            .delivery_leg(msg.process_id, 55037)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        evidence
            .delivery_leg(parent, 55078)
            .await
            .unwrap()
            .is_none()
    );

    sender.send(&msg).await.unwrap();
    assert_eq!(
        evidence.delivery_leg(parent, 55037).await.unwrap(),
        Some(leg.clone())
    );
    assert_eq!(
        evidence
            .outbound_legs(&msg.message_id.to_string())
            .await
            .unwrap()
            .len(),
        2
    );
    let key = format!(
        "{}/out/{}/{}",
        msg.tenant_id,
        msg.message_id,
        signed.record_id()
    );
    Box::pin(check_stored_delivery(
        &store, &evidence, parent, key, signed, leg,
    ))
    .await;
}

async fn check_stored_delivery(
    store: &SlateDbStore,
    evidence: &As4Evidence,
    parent: mako_engine::ids::ProcessId,
    key: String,
    signed: asx::AuditRecord,
    leg: makod::as4_evidence::DeliveryLeg,
) {
    let ns = mako_engine::store_slatedb::KvNamespace::new("as4ev/");
    let export = serde_json::to_value(&signed).unwrap();
    assert!(signed.receipt().unwrap().is_nrr());
    let mut unbound = export.clone();
    unbound["signal"]
        .as_object_mut()
        .unwrap()
        .remove("ref_to_message_id");
    let stored: asx::AuditRecord = serde_json::from_value(unbound).unwrap();
    let receipt = stored.receipt().unwrap();
    assert_eq!(receipt.ref_to_message_id(), None);
    assert!(!receipt.is_nrr(), "a receipt must identify its message");
    for (field, invalid) in [
        ("/signal/signed", false.into()),
        ("/signal/ref_to_message_id", serde_json::Value::Null),
        ("/signal/ref_to_message_id", "foreign@mako.test".into()),
        (
            "/signal/ref_to_message_id",
            format!("<{}>", signed.message_id()).into(),
        ),
        ("/signal/nrr", serde_json::json!([])),
        ("/signal/nrr/0/digest", "AQID".into()),
        ("/signal/nrr/0/digest_algorithm", "other".into()),
        ("/references", serde_json::json!([])),
        ("/signer/certificate_der", "AQID".into()),
        ("/direction", "inbound".into()),
        ("/protocol", "as2".into()),
        ("/local_party", "another-party".into()),
    ] {
        let mut incomplete = export.clone();
        *incomplete.pointer_mut(field).unwrap() = invalid;
        store
            .kv_put(ns, &key, &serde_json::to_vec(&incomplete).unwrap())
            .await
            .unwrap();
        assert!(
            evidence.delivery_leg(parent, 55037).await.is_err(),
            "{field}"
        );
    }
    for key_name in ["references", "signal/nrr"] {
        let mut duplicate = export.clone();
        let refs = duplicate
            .pointer_mut(&format!("/{key_name}"))
            .unwrap()
            .as_array_mut()
            .unwrap();
        refs[1] = refs[0].clone();
        store
            .kv_put(ns, &key, &serde_json::to_vec(&duplicate).unwrap())
            .await
            .unwrap();
        assert!(
            evidence.delivery_leg(parent, 55037).await.is_err(),
            "{key_name}"
        );
    }
    let mut extra = export.clone();
    let echoes = extra["signal"]["nrr"].as_array_mut().unwrap();
    let mut unexpected = echoes[0].clone();
    unexpected["uri"] = "cid:extra".into();
    echoes.push(unexpected);
    store
        .kv_put(ns, &key, &serde_json::to_vec(&extra).unwrap())
        .await
        .unwrap();
    assert!(evidence.delivery_leg(parent, 55037).await.is_err());
    let mut reordered = export.clone();
    reordered["signal"]["nrr"].as_array_mut().unwrap().reverse();
    store
        .kv_put(ns, &key, &serde_json::to_vec(&reordered).unwrap())
        .await
        .unwrap();
    assert_eq!(
        evidence.delivery_leg(parent, 55037).await.unwrap(),
        Some(leg)
    );
    let mut test = export;
    test["service"] = mako_as4::Service::Fahrplan.uri().into();
    test["action"] = "http://docs.oasis-open.org/ebxml-msg/ebms/v3.0/ns/core/200704/test".into();
    store
        .kv_put(ns, &key, &serde_json::to_vec(&test).unwrap())
        .await
        .unwrap();
    assert!(evidence.delivery_leg(parent, 55037).await.is_err());
    store.kv_delete(ns, &key).await.unwrap();
    assert!(evidence.delivery_leg(parent, 55037).await.is_err());
}

/// The step-5 signal must be signed even when the applicant is hosted by this deployment.
#[tokio::test]
async fn a_linked_confirmation_to_a_hosted_supplier_uses_its_signed_market_route() {
    use mako_engine::{
        builder::As4Sender as _,
        ids::{ProcessId, ProcessIdentity, TenantId},
        registry::ProcessRegistry as _,
        version::WorkflowId,
    };
    use makod::{as4_evidence::DeliveryKind, config::PartyConfig, party_registry::MpIdRegistry};
    let pki = Pki::new();
    let transport = Loopback::new();
    let received = mount_partner(&pki, &transport, 0);
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let tenant = TenantId::from_tenant(OWN);
    let own = |id: &str, role: &str, primary| PartyConfig {
        mp_id: id.into(),
        roles: vec![role.into()],
        primary,
        as4: None,
        agency: None,
    };
    let parties = Arc::new(
        MpIdRegistry::from_config(&[own(OWN, "NB", true), own(PARTNER, "LF", false)]).unwrap(),
    );
    let (sender, evidence) = sender_with_parties(
        pki.makod(&transport, UnbekannteAbsender::NurKonfigurierte),
        store.clone(),
        parties,
    );

    let mut payload = super::e2e_gpke_antwort_conformance::antwort_payload(55002, true);
    payload["sender"] = OWN.into();
    payload["receiver"] = PARTNER.into();
    let mut msg = crate::support::outbox_message("UTILMD", PARTNER, payload);
    msg.tenant_id = tenant;
    msg.workflow_name = "gpke-supplier-change".into();
    msg.first_attempt_at = Some(time::OffsetDateTime::now_utc());

    // Without a linked inquiry the ordinary recipient route has no configured local dispatcher here.
    assert!(sender.send(&msg).await.is_err());
    assert!(received.0.lock().unwrap().is_empty());
    let inquiry = ProcessId::new();
    store
        .as_process_registry()
        .register_correlated(
            tenant,
            &format!("meldepflicht:{}", msg.process_id),
            inquiry,
            ProcessIdentity::new(
                inquiry,
                tenant,
                WorkflowId::new("gpke-beendigung-zuordnung", "FV2026-10-01"),
            ),
        )
        .await
        .unwrap();
    sender.send(&msg).await.unwrap();
    let leg = evidence
        .delivery_leg(msg.process_id, 55002)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(leg.kind, DeliveryKind::SignedAs4);
    assert_eq!(leg.recipient, PARTNER);
    assert_eq!(leg.cause_event_id, msg.causation_event_id);
    assert_eq!(received.0.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_receipt_does_not_authorize_an_invalid_unz() {
    use mako_engine::{outbox::OutboxStore as _, registry::ProcessRegistry as _};
    let pki = Pki::new();
    let loopback = Loopback::new();
    let inbox = mount_inbox(&pki, &loopback, UnbekannteAbsender::NurKonfigurierte, true).await;
    let partner = pki.counterparty(&pki.partner, &loopback);
    let mut wire = utilmd_55001(PARTNER, OWN);
    let unz = wire.windows(6).rposition(|w| w == b"UNZ+1+").unwrap();
    wire[unz + 4] = b'0';
    partner
        .send(push(&pki.own.partner(OWN_URL), wire, "bad-count"))
        .await
        .expect("transport receipt");
    let found = inbox
        .store
        .as_process_registry()
        .lookup_correlated(mako_engine::ids::TenantId::from_tenant(OWN), "51238696781")
        .await
        .unwrap();
    assert!(found.is_empty());
    let queued = inbox.store.pending_now(10).await.unwrap();
    assert_eq!(queued.len(), 2);
    let entry = |kind: &str| {
        queued
            .iter()
            .find(|m| m.message_type.as_ref() == kind)
            .unwrap()
    };
    assert_eq!(entry("CONTRL").payload["syntax_error"], "29");
    let evidence = &entry("MessageReceived").payload;
    assert_eq!(evidence["message"], "UTILMD");
    assert_eq!(evidence.get("process"), Some(&serde_json::Value::Null));
}
