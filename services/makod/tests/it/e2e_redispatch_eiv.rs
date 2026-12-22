//! End to end: mako as Einsatzverantwortlicher against mako as
//! Anschlussnetzbetreiber in the role of the Data Provider.
//!
//! ```text
//!   EIV (tenant A)                                    ANB as DP (tenant B)
//!   ──────────────────────────────────────────────────────────────────────
//!   redispatch.eiv.planungsdaten.senden ─ PRSD A14 ─► redispatch-planungsdaten
//!   (Bestaetigt) ◄──────────── AcknowledgementDocument A01
//!   (Klaerfall)  ◄──────────── AcknowledgementDocument A02 + Z16
//!   redispatch-eiv-abruf ◄──── ActivationDocument A96 (Aufforderungsfall)
//!   redispatch.eiv.abruf.freigeben (a person) ─ A41 ─►
//!   (Bestaetigt) ◄──────────── AcknowledgementDocument A01
//! ```
//!
//! Both sides share one store with a tenant each. The documents are built
//! through `redispatch-xml` and pass its validation on both sides; the
//! `ReceiverRole` is what sends each to the right side.

use std::sync::Arc;

use mako_engine::envelope::Akteur;
use mako_engine::ids::TenantId;
use mako_engine::outbox::OutboxStore;
use mako_engine::process::Process;
use mako_engine::registry::ProcessRegistry;
use mako_engine::store_slatedb::SlateDbStore;
use mako_engine::workflow::Workflow;
use mako_redispatch::eiv;
use makod::commands_api::{CommandsApiState, DispatchOutcome, dispatch_command};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
use redispatch_xml::Document;
use redispatch_xml::documents::acknowledgement::{
    AckReason, AckReasonCode, AckReceivingDocType, AcknowledgementDocument,
};
use redispatch_xml::documents::activation::{
    ActivationDocType, ActivationDocument, ActivationProcessType, ActivationTimeSeries,
    EicCodingScheme, ResourceObjectCodingScheme, TimeSeriesBusinessType, TimeSeriesStatus,
};
use redispatch_xml::documents::planned_resource_schedule::{
    PlannedResourceScheduleDocument, PlannedResourceTimeSeries, Product, PrsBusinessType,
    PrsDocType, PrsProcessType,
};
use redispatch_xml::types::{
    AttrV, AttrVWithScheme, CodingScheme, ControlZone, Decimal3, Direction, DocumentId,
    DocumentVersion, Interval, MarketParticipantId, MarketRoleType, MeasureUnit, Period,
    TimeInterval, UtcDateTime,
};
use time::macros::datetime;

const EIV_MP_ID: &str = "9900000000003";
const ANB_MP_ID: &str = "9900000000010";
const SR_ID: &str = "C1234567890";
const BTR_MP_ID: &str = "9900000000027";

fn mp(id: &str) -> AttrVWithScheme<MarketParticipantId> {
    AttrVWithScheme {
        v: MarketParticipantId::new(id).unwrap(),
        coding_scheme: CodingScheme::Nde,
    }
}

fn doc_id(id: &str) -> AttrV<DocumentId> {
    AttrV {
        v: DocumentId::new(id).unwrap(),
    }
}

fn interval() -> AttrV<TimeInterval> {
    AttrV {
        v: TimeInterval::new(
            datetime!(2026-11-21 23:00:00 UTC),
            datetime!(2026-11-22 23:00:00 UTC),
        )
        .unwrap(),
    }
}

fn period() -> Period {
    Period {
        time_interval: interval(),
        resolution: AttrV {
            v: "PT15M".to_owned(),
        },
        intervals: vec![Interval {
            pos: AttrV { v: 1 },
            qty: AttrV {
                v: Decimal3::new(2.5).unwrap(),
            },
            reasons: vec![],
        }],
    }
}

fn now() -> AttrV<UtcDateTime> {
    AttrV {
        v: UtcDateTime::new(datetime!(2026-11-21 10:00:00 UTC)).unwrap(),
    }
}

fn xml(doc: impl Into<Document>) -> String {
    String::from_utf8(redispatch_xml::serialize(&doc.into()).unwrap()).unwrap()
}

/// The EIV's plan for its SR, to the DP (`PlannedResourceScheduleDocument`
/// AWT 1.0f S. 3, Prozessschritt 1).
pub(super) fn plan(mrid: &str) -> String {
    xml(PlannedResourceScheduleDocument {
        original_sender_identification: None,
        original_document_identification: None,
        original_document_version: None,
        original_document_date_time: None,
        document_identification: doc_id(mrid),
        document_version: AttrV {
            v: DocumentVersion::new(1).unwrap(),
        },
        document_type: AttrV {
            v: PrsDocType::DayAheadPlan,
        },
        process_type: AttrV {
            v: PrsProcessType::Forecast,
        },
        sender_identification: mp(EIV_MP_ID),
        sender_role: AttrV {
            v: MarketRoleType::ResourceProvider,
        },
        receiver_identification: mp(ANB_MP_ID),
        receiver_role: AttrV {
            v: MarketRoleType::DataProvider,
        },
        document_date_time: now(),
        time_period_covered: interval(),
        time_series: vec![PlannedResourceTimeSeries {
            original_time_series_identification: None,
            requesting_grid_operator: None,
            time_series_identification: doc_id("TS-1"),
            business_type: AttrV {
                v: PrsBusinessType::Production,
            },
            direction: None,
            connecting_area: Some(AttrVWithScheme {
                v: ControlZone::TennetDe,
                coding_scheme: EicCodingScheme::Eic,
            }),
            resource_object: None,
            product: AttrV {
                v: Product::ActivePower,
            },
            acquiring_area: None,
            grid_element: None,
            measurement_unit: AttrV {
                v: MeasureUnit::Megawatt,
            },
            status: None,
            resource_provider: None,
            period: period(),
        }],
    })
}

fn reduced_master_data(id: &str) -> String {
    use redispatch_xml::documents::stammdaten::*;
    let party = |id| StammdatenParticipantRef {
        code: mp(id).v,
        codierung: Codierung::Nde,
    };
    xml(Stammdaten {
        document_identification: doc_id(id).v,
        document_type: StammdatenDocType::Reduced,
        erstellungszeitpunkt: now().v,
        sender: party(EIV_MP_ID),
        senderrolle: StammdatenSenderRole::ResourceProvider,
        empfaenger: party(ANB_MP_ID),
        empfaengerrolle: StammdatenReceiverRole::DataProvider,
        ref_dokument_id: None,
        original_sender: None,
        original_dokument_id: None,
        original_erstellungszeitpunkt: None,
        gueltig_ab: now().v,
        meldungsstatus: Meldungsstatus::Deactivation,
        sr_objekte: vec![],
        existenzende: None,
        bilanzkreis_ausgleichsfahrplan_anf_nb: None,
    })
}

/// Initial Stammdaten of [`SR_ID`] with one TR run by [`BTR_MP_ID`].
fn stammdaten_mit_sr(id: &str, duldungsfall: bool) -> String {
    use redispatch_xml::documents::activation::ResourceObjectCodingScheme;
    use redispatch_xml::documents::stammdaten::*;
    let party = |id| StammdatenParticipantRef {
        code: mp(id).v,
        codierung: Codierung::Nde,
    };
    xml(Stammdaten {
        document_identification: doc_id(id).v,
        document_type: StammdatenDocType::Reduced,
        erstellungszeitpunkt: now().v,
        sender: party(EIV_MP_ID),
        senderrolle: StammdatenSenderRole::ResourceProvider,
        empfaenger: party(ANB_MP_ID),
        empfaengerrolle: StammdatenReceiverRole::DataProvider,
        ref_dokument_id: None,
        original_sender: None,
        original_dokument_id: None,
        original_erstellungszeitpunkt: None,
        gueltig_ab: now().v,
        meldungsstatus: Meldungsstatus::Creation,
        sr_objekte: vec![SrObjekt {
            codierung: ResourceObjectCodingScheme::Nde,
            code: SR_ID.to_owned(),
            klarname: None,
            anschluss_netzbetreiber: NbRef {
                code: mp(ANB_MP_ID).v,
                codierung: Codierung::Nde,
            },
            anweisender_netzbetreiber: None,
            betroffene_netzbetreiber: vec![],
            weitere_betroffene_netzbetreiber: vec![],
            einsatzverantwortlicher: Some(party(EIV_MP_ID)),
            energietraeger: None,
            verguetungsart: None,
            status_duldungsfall: Some(if duldungsfall {
                StatusDuldungsfall::Yes
            } else {
                StatusDuldungsfall::No
            }),
            steuerbarkeit: None,
            abrufart_aufforderungsfall: None,
            bilanzierungsmodell: Bilanzierungsmodell::Prognose,
            individuelle_quote: None,
            bearbeitungszeit_eiv: None,
            regelzone: Regelzone::TennetDe,
            technische_parameter: None,
            enthaltene_tr: vec![EnthaltenesTr {
                codierung: ResourceObjectCodingScheme::Nde,
                code: "D1234567890".to_owned(),
                ma_str_nr: None,
                klarname: None,
                typ: "SEE".to_owned(),
                code_kraftwerk: None,
                zuordnung_speicher: vec![],
                marktlokationen: vec![],
                eeg_anlagenschluessel: vec![],
                abrechnungsmodell: Abrechnungsmodell::Pauschal,
                betreiber_tr: Some(party(BTR_MP_ID)),
                betrieb: None,
                technische_parameter: None,
            }],
        }],
        existenzende: None,
        bilanzkreis_ausgleichsfahrplan_anf_nb: None,
    })
}

fn unavailability(id: &str) -> String {
    use redispatch_xml::documents::unavailability::*;
    use redispatch_xml::types::{SimpleContent, UtcMinuteDateTime};
    let party = |id: &str| SimpleContent {
        value: id.to_owned(),
        coding_scheme: CodingScheme::Nde,
    };
    xml(UnavailabilityMarketDocument {
        m_rid: doc_id(id).v,
        revision_number: DocumentVersion::new(1).unwrap(),
        doc_type: UnavailabilityDocType::ForcedUnavailability,
        process_type: UnavailabilityProcessType::OutageInfo,
        created_date_time: now().v,
        sender_m_rid: party(EIV_MP_ID),
        sender_market_role: UnavailabilityMarketRoleType::ResourceProvider,
        receiver_m_rid: party(ANB_MP_ID),
        receiver_market_role: UnavailabilityMarketRoleType::DataProvider,
        unavailability_time_interval: UnavailabilityTimeInterval {
            start: UtcMinuteDateTime::new(datetime!(2026-11-21 23:00 UTC)).unwrap(),
            end: UtcMinuteDateTime::new(datetime!(2026-11-22 23:00 UTC)).unwrap(),
        },
        doc_status: Some(DocStatus {
            value: "A13".into(),
        }),
        time_series: vec![],
    })
}

fn cost_sheet(id: &str) -> String {
    use redispatch_xml::documents::kostenblatt::*;
    xml(Kostenblatt {
        original_sender_identification: None,
        original_document_identification: None,
        original_document_version: None,
        original_document_date_time: None,
        document_identification: doc_id(id),
        document_version: AttrV {
            v: DocumentVersion::new(1).unwrap(),
        },
        document_type: AttrV {
            v: KostenblattDocType::Kostenblatt,
        },
        process_type: AttrV {
            v: KostenblattProcessType::Forecast,
        },
        sender_identification: mp(EIV_MP_ID),
        sender_role: AttrV {
            v: MarketRoleType::ResourceProvider,
        },
        receiver_identification: mp(ANB_MP_ID),
        receiver_role: AttrV {
            v: MarketRoleType::DataProvider,
        },
        document_date_time: now(),
        time_period_covered: interval(),
        time_series: vec![CostTimeSeries {
            time_series_identification: doc_id("COST-1"),
            business_type: AttrV {
                v: CostBusinessType::StartupCosts,
            },
            product: AttrV {
                v: Product::ActivePower,
            },
            measurement_unit: AttrV { v: "MAW".into() },
            period: period(),
            resource_provider: None,
            status: None,
            original_time_series_identification: None,
            curve_type: None,
            direction: None,
            connecting_area: None,
            resource_object: None,
        }],
    })
}

/// The DP's acknowledgement of `quittiert`, to the EIV.
pub(super) fn quittung(
    mrid: &str,
    quittiert: &str,
    kind: AckReceivingDocType,
    angenommen: bool,
) -> String {
    let reasons = if angenommen {
        vec![AckReason {
            code: AttrV {
                v: AckReasonCode::FullyAccepted,
            },
            text: None,
        }]
    } else {
        vec![
            AckReason {
                code: AttrV {
                    v: AckReasonCode::FullyRejected,
                },
                text: None,
            },
            AckReason {
                code: AttrV {
                    v: AckReasonCode::NotPermitted,
                },
                text: Some("nicht zulässig gemäß AWT".to_owned()),
            },
        ]
    };
    xml(AcknowledgementDocument {
        document_identification: doc_id(mrid),
        document_date_time: now(),
        sender_identification: mp(ANB_MP_ID),
        sender_role: AttrV {
            v: MarketRoleType::DataProvider,
        },
        receiver_identification: mp(EIV_MP_ID),
        receiver_role: AttrV {
            v: MarketRoleType::ResourceProvider,
        },
        receiving_document_identification: Some(doc_id(quittiert)),
        receiving_document_version: (kind != AckReceivingDocType::ReducedMasterData).then(|| {
            AttrV {
                v: DocumentVersion::new(1).unwrap(),
            }
        }),
        receiving_document_type: Some(AttrV { v: kind }),
        receiving_payload_name: None,
        date_time_receiving_document: Some(now()),
        time_series_rejections: vec![],
        reasons,
    })
}

/// An `ActivationDocument` between the DP and the EIV.
fn aktivierung(
    mrid: &str,
    typ: ActivationDocType,
    status: TimeSeriesStatus,
    (sender, sender_role): (&str, MarketRoleType),
    (receiver, receiver_role): (&str, MarketRoleType),
) -> String {
    xml(ActivationDocument {
        schedule_time_series: vec![],
        document_identification: doc_id(mrid),
        document_version: AttrV {
            v: DocumentVersion::new(1).unwrap(),
        },
        document_type: AttrV { v: typ },
        process_type: AttrV {
            v: ActivationProcessType::Redispatch,
        },
        sender_identification: mp(sender),
        sender_role: AttrV { v: sender_role },
        receiver_identification: mp(receiver),
        receiver_role: AttrV { v: receiver_role },
        creation_date_time: now(),
        activation_time_interval: interval(),
        order_identification: (typ == ActivationDocType::ActivationResponse)
            .then(|| doc_id("ACO-1")),
        order_identification_version: (typ == ActivationDocType::ActivationResponse).then(|| {
            AttrV {
                v: DocumentVersion::new(1).unwrap(),
            }
        }),
        time_series: vec![ActivationTimeSeries {
            allocation_identification: doc_id("AL-1"),
            resource_provider: None,
            business_type: AttrV {
                v: TimeSeriesBusinessType::InternalRedispatch,
            },
            acquiring_area: AttrVWithScheme {
                v: "10YCB-GERMANY--8".to_owned(),
                coding_scheme: EicCodingScheme::Eic,
            },
            connecting_area: AttrVWithScheme {
                v: ControlZone::TennetDe,
                coding_scheme: EicCodingScheme::Eic,
            },
            measure_unit: AttrV {
                v: MeasureUnit::Megawatt,
            },
            direction: AttrV { v: Direction::Down },
            status: AttrV { v: status },
            resource_object: AttrVWithScheme {
                v: SR_ID.to_owned(),
                coding_scheme: ResourceObjectCodingScheme::Nde,
            },
            senders_document_identification: None,
            senders_document_version: None,
            senders_document_date_time: None,
            senders_time_series_identification: None,
            original_sender_identification: None,
            original_document_identification: None,
            original_document_version: None,
            original_document_date_time: None,
            original_allocation_identification: None,
            period: period(),
        }],
        reason: None,
    })
}

fn command_state(store: &Arc<SlateDbStore>, tenant: TenantId) -> CommandsApiState {
    CommandsApiState {
        tenant_id: tenant,
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::support::single_party(EIV_MP_ID),
        configured_marktrollen: vec!["EIV".to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
            (**store).clone(),
            tenant,
        )),
        maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((**store).clone()),
        store: Arc::clone(store),
        marktd_client: None,
    }
}

async fn state_of<W>(store: &Arc<SlateDbStore>, tenant: TenantId, key: &str) -> W::State
where
    W: Workflow + WorkflowName,
    W::State: serde::Serialize,
{
    let identity = store
        .as_process_registry()
        .lookup_correlated(tenant, key)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.workflow_id.name.as_ref() == <W as WorkflowName>::NAME)
        .unwrap_or_else(|| panic!("no process under {key}"));
    Process::<W, Arc<SlateDbStore>>::from_identity(Arc::clone(store), identity)
        .state()
        .await
        .unwrap()
}

/// The name each workflow's processes run under, for [`state_of`].
trait WorkflowName {
    const NAME: &'static str;
}
impl WorkflowName for eiv::PlanungsdatenSendungWorkflow {
    const NAME: &'static str = eiv::planungsdaten::WORKFLOW_NAME;
}
impl WorkflowName for eiv::AbrufWorkflow {
    const NAME: &'static str = eiv::abruf::WORKFLOW_NAME;
}

#[tokio::test]
async fn mako_as_eiv_against_mako_as_anb() {
    let store = Arc::new(SlateDbStore::open_in_memory().await.expect("store"));
    let tenant_eiv = TenantId::from_tenant(EIV_MP_ID);
    let tenant_anb = TenantId::from_tenant(ANB_MP_ID);
    let eiv_state = command_state(&store, tenant_eiv);
    let eiv_ingest = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_eiv,
    )
    .with_eiv_antwortfenster(Some(time::Duration::minutes(10)));
    let anb_ingest = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_anb,
    );
    let ingest = |d: &EdifactIngestDispatcher, xml: String| {
        let d = d.clone();
        async move {
            makod::redispatch_xml_ingest::dispatch_redispatch_xml(
                &d,
                xml.as_bytes(),
                time::OffsetDateTime::now_utc(),
                None,
            )
            .await
            .expect("ingest")
        }
    };

    // 1. The plan goes out, validated, and reaches the ANB's own workflow.
    let out = dispatch_command(
        &eiv_state,
        Akteur::System,
        "redispatch.eiv.planungsdaten.senden",
        &serde_json::json!({ "dokument": plan("PRSD-1") }),
    )
    .await
    .expect("the plan is accepted");
    assert!(matches!(out, DispatchOutcome::Spawned { .. }), "{out:?}");
    let at_anb = ingest(&anb_ingest, plan("PRSD-1")).await;
    assert!(
        matches!(&at_anb, IngestOutcome::Spawned { workflow_name, .. } if *workflow_name == "redispatch-planungsdaten"),
        "{at_anb:?}"
    );

    // One document number can occur in several independently acknowledged families.
    for (command, wire, kind) in [
        (
            "redispatch.eiv.stammdaten.senden",
            reduced_master_data("SHARED"),
            AckReceivingDocType::ReducedMasterData,
        ),
        (
            "redispatch.eiv.nichtbeanspruchbarkeit.senden",
            unavailability("SHARED"),
            AckReceivingDocType::ForcedUnavailability,
        ),
        (
            "redispatch.eiv.kostenblatt.senden",
            cost_sheet("SHARED"),
            AckReceivingDocType::Kostenblatt,
        ),
    ] {
        let issued = dispatch_command(
            &eiv_state,
            Akteur::System,
            command,
            &serde_json::json!({"dokument":wire}),
        )
        .await
        .unwrap();
        let reply = quittung("ACK-SHARED", "SHARED", kind, true);
        let received = ingest(&eiv_ingest, reply).await;
        assert!(
            matches!((issued,received), (DispatchOutcome::Spawned {process_id:a}, IngestOutcome::Dispatched {process_id:b,..}) if a == b),
            "{command}"
        );
    }

    // Two recorded owners make the receipt ambiguous even when both match the full XML address.
    {
        let ambiguous = quittung("AMB-ACK", "AMB", AckReceivingDocType::DayAheadPlan, true);
        let key = format!(
            "redispatch-ack:{}",
            serde_json::json!([
                [EIV_MP_ID, ANB_MP_ID],
                "AMB",
                AckReceivingDocType::DayAheadPlan,
                redispatch_xml::types::DocumentVersion::new(1).unwrap(),
                "2026-11-21T10:00:00Z"
            ])
        );
        let registry = store.as_process_registry();
        for _ in 0..2 {
            let process_id = mako_engine::ids::ProcessId::new();
            let identity = mako_engine::ids::ProcessIdentity::new(
                process_id,
                tenant_eiv,
                mako_engine::version::WorkflowId::new(
                    "redispatch-eiv-planungsdaten",
                    "FV2026-02-19",
                ),
            );
            registry
                .register_correlated(tenant_eiv, &key, process_id, identity)
                .await
                .unwrap();
        }
        let result = ingest(&eiv_ingest, ambiguous).await;
        assert!(
            matches!(
                result,
                IngestOutcome::Skipped {
                    reason: "ambiguous_market_reference",
                    ..
                }
            ),
            "{result:?}"
        );
    }

    let receipt = quittung("ACK-1", "PRSD-1", AckReceivingDocType::DayAheadPlan, true);
    for (field, wrong) in [
        (
            r#"<ReceivingDocumentVersion v="1"/>"#,
            r#"<ReceivingDocumentVersion v="2"/>"#,
        ),
        (
            r#"<ReceivingDocumentType v="A14"/>"#,
            r#"<ReceivingDocumentType v="A41"/>"#,
        ),
        (
            r#"<DateTimeReceivingDocument v="2026-11-21T10:00:00Z"/>"#,
            r#"<DateTimeReceivingDocument v="2026-11-21T10:00:01Z"/>"#,
        ),
        (r#"<ReceivingDocumentType v="A14"/>"#, ""),
        (ANB_MP_ID, "9900000000003"),
        (EIV_MP_ID, "9900000000010"),
        (r#"<SenderRole v="A39"/>"#, r#"<SenderRole v="A18"/>"#),
    ] {
        let other = receipt.replace(field, wrong);
        assert_ne!(other, receipt, "test must change {field}");
        let result = ingest(&eiv_ingest, other).await;
        assert!(
            matches!(result, IngestOutcome::Skipped { .. }),
            "{field}: {result:?}"
        );
    }
    let revised =
        plan("PRSD-1").replace(r#"<DocumentVersion v="1"/>"#, r#"<DocumentVersion v="2"/>"#);
    let revision_body = serde_json::json!({ "dokument": revised });
    let send_revision = || {
        dispatch_command(
            &eiv_state,
            Akteur::System,
            "redispatch.eiv.planungsdaten.senden",
            // The two versions deliberately have the same document ID.
            &revision_body,
        )
    };
    let DispatchOutcome::Spawned {
        process_id: revised_id,
    } = send_revision().await.unwrap()
    else {
        panic!("revision must be registered")
    };
    let second_receipt = receipt.replace(
        r#"<ReceivingDocumentVersion v="1"/>"#,
        r#"<ReceivingDocumentVersion v="2"/>"#,
    );
    assert!(
        matches!(ingest(&eiv_ingest, second_receipt.clone()).await, IngestOutcome::Dispatched {process_id, ..} if process_id == revised_id)
    );
    assert!(
        matches!(send_revision().await.unwrap(), DispatchOutcome::Dispatched { process_id } if process_id == revised_id)
    );
    let changed = revision_body["dokument"]
        .as_str()
        .unwrap()
        .replace("TS-1", "TS-2");
    assert_ne!(changed, revision_body["dokument"]);
    assert!(
        dispatch_command(
            &eiv_state,
            Akteur::System,
            "redispatch.eiv.planungsdaten.senden",
            &serde_json::json!({"dokument":changed})
        )
        .await
        .is_err()
    );
    let foreign_sender = plan("FOREIGN").replace(EIV_MP_ID, ANB_MP_ID);
    assert!(
        dispatch_command(
            &eiv_state,
            Akteur::System,
            "redispatch.eiv.planungsdaten.senden",
            &serde_json::json!({"dokument":foreign_sender})
        )
        .await
        .is_err()
    );
    // 2. A positive acknowledgement records it.
    let back = ingest(
        &eiv_ingest,
        quittung("ACK-1", "PRSD-1", AckReceivingDocType::DayAheadPlan, true),
    )
    .await;
    assert!(
        matches!((&back, &out), (IngestOutcome::Dispatched { process_id, .. }, DispatchOutcome::Spawned { process_id: original }) if process_id == original)
    );
    // 3. A negative one opens a Klärfall naming the document and the reason.
    dispatch_command(
        &eiv_state,
        Akteur::System,
        "redispatch.eiv.planungsdaten.senden",
        &serde_json::json!({ "dokument": plan("PRSD-2") }),
    )
    .await
    .expect("the second plan is accepted");
    ingest(
        &eiv_ingest,
        quittung("ACK-2", "PRSD-2", AckReceivingDocType::DayAheadPlan, false),
    )
    .await;
    assert!(matches!(
        state_of::<eiv::PlanungsdatenSendungWorkflow>(&store, tenant_eiv, "PRSD-2").await,
        eiv::SendungState::Klaerfall {
            klaerung: eiv::Klaerung::Abgelehnt { .. },
            ..
        }
    ));
    let pending = OutboxStore::pending(&*store, 100, time::OffsetDateTime::now_utc())
        .await
        .unwrap();
    let notice = pending
        .iter()
        .find(|m| &*m.message_type == mako_engine::outbox::PROCESS_FAILED)
        .expect("the Klärfall is announced");
    let reason = notice.payload["reason"].as_str().unwrap();
    assert!(
        reason.contains("PRSD-2") && reason.contains("Z16"),
        "{reason}"
    );

    // 4. The plan is refused when it is not the EIV's to send.
    let fremd = plan("PRSD-3").replace(r#"<SenderRole v="A27"/>"#, r#"<SenderRole v="A18"/>"#);
    assert!(
        dispatch_command(
            &eiv_state,
            Akteur::System,
            "redispatch.eiv.planungsdaten.senden",
            &serde_json::json!({ "dokument": fremd }),
        )
        .await
        .is_err()
    );

    // 5. An activation addressed to the EIV waits for a person — and a
    //    deployment that is no EIV does not take it for its own.
    let aco = aktivierung(
        "ACO-1",
        ActivationDocType::RedispatchActivation,
        TimeSeriesStatus::Ordered,
        (ANB_MP_ID, MarketRoleType::DataProvider),
        (EIV_MP_ID, MarketRoleType::ResourceProvider),
    );
    let not_ours = ingest(&anb_ingest, aco.clone()).await;
    assert!(
        matches!(not_ours, IngestOutcome::Skipped { .. }),
        "a Netzbetreiber deployment answered as EIV: {not_ours:?}"
    );
    let aco_key = eiv::abruf::order_key(ANB_MP_ID, EIV_MP_ID, "ACO-1", 1);
    let opened = ingest(&eiv_ingest, aco).await;
    assert!(
        matches!(opened, IngestOutcome::Spawned { .. }),
        "{opened:?}"
    );
    assert!(matches!(
        state_of::<eiv::AbrufWorkflow>(&store, tenant_eiv, &aco_key).await,
        eiv::AbrufState::EntscheidungOffen(_)
    ));

    // 6. Nothing but a person releases the Rückmeldung zur Umsetzbarkeit.
    let rueckmeldung = aktivierung(
        "ACR-1",
        ActivationDocType::ActivationResponse,
        TimeSeriesStatus::Available,
        (EIV_MP_ID, MarketRoleType::ResourceProvider),
        (ANB_MP_ID, MarketRoleType::DataProvider),
    );
    assert!(matches!(
        ingest(&anb_ingest, rueckmeldung.clone()).await,
        IngestOutcome::Skipped { .. }
    ));
    for changed in [
        rueckmeldung.replace(
            r#"<OrderIdentification v="ACO-1"/>"#,
            r#"<OrderIdentification v="ACO-2"/>"#,
        ),
        rueckmeldung.replace(
            r#"<OrderIdentificationVersion v="1"/>"#,
            r#"<OrderIdentificationVersion v="2"/>"#,
        ),
        rueckmeldung.replace(r#"<OrderIdentificationVersion v="1"/>"#, ""),
    ] {
        assert_ne!(changed, rueckmeldung);
        let body = serde_json::json!({ "abruf_mrid": "ACO-1", "dokument": changed });
        assert!(
            dispatch_command(
                &eiv_state,
                Akteur::Person {
                    principal: "disponentin".into()
                },
                "redispatch.eiv.abruf.freigeben",
                &body
            )
            .await
            .is_err()
        );
    }
    let body = serde_json::json!({ "abruf_mrid": "ACO-1", "dokument": rueckmeldung });
    assert!(
        dispatch_command(
            &eiv_state,
            Akteur::System,
            "redispatch.eiv.abruf.freigeben",
            &body
        )
        .await
        .is_err(),
        "an unattended caller answered the activation"
    );
    let released = dispatch_command(
        &eiv_state,
        Akteur::Person {
            principal: "disponentin".to_owned(),
        },
        "redispatch.eiv.abruf.freigeben",
        &body,
    )
    .await
    .expect("a person releases it");
    assert!(
        matches!(released, DispatchOutcome::Dispatched { .. }),
        "{released:?}"
    );
    match state_of::<eiv::AbrufWorkflow>(&store, tenant_eiv, &aco_key).await {
        eiv::AbrufState::Freigegeben(akte) => assert_eq!(
            akte.freigabe.unwrap().freigegeben_von,
            "disponentin",
            "the release names the person"
        ),
        other => panic!("{other:?}"),
    }

    // 7. The DP's acknowledgement of the Rückmeldung closes the activation.
    let back = ingest(
        &eiv_ingest,
        quittung(
            "ACK-3",
            "ACR-1",
            AckReceivingDocType::ActivationResponse,
            true,
        ),
    )
    .await;
    assert!(matches!(back, IngestOutcome::Dispatched { .. }), "{back:?}");
    assert!(matches!(
        state_of::<eiv::AbrufWorkflow>(&store, tenant_eiv, &aco_key).await,
        eiv::AbrufState::Bestaetigt { .. }
    ));
}

/// Whether an activation is the EIV's to answer is decided by the SR's
/// `Status_Duldungsfall` in the EIV's own acknowledged Stammdaten (Stammdaten
/// AWT 1.4b S. 3): in the Duldungsfall it goes on to the Betreiber der
/// technischen Ressource (ActivationDocument AWT 1.1f S. 7, Prozessschritt 4)
/// and no Rückmeldung zur Umsetzbarkeit is owed (S. 35), so no person is asked
/// and no answer window runs. Stammdaten the DP has not acknowledged decide
/// nothing, and an activation they cannot decide waits for a person.
#[tokio::test]
async fn the_acknowledged_status_duldungsfall_decides_who_handles_an_activation() {
    use mako_engine::deadline::DeadlineStore as _;
    let store = Arc::new(SlateDbStore::open_in_memory().await.expect("store"));
    let tenant_eiv = TenantId::from_tenant(EIV_MP_ID);
    let eiv_state = command_state(&store, tenant_eiv);
    let eiv_ingest = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_eiv,
    )
    .with_eiv_antwortfenster(Some(time::Duration::minutes(10)));
    let ingest = |xml: String| {
        let d = eiv_ingest.clone();
        async move {
            makod::redispatch_xml_ingest::dispatch_redispatch_xml(
                &d,
                xml.as_bytes(),
                time::OffsetDateTime::now_utc(),
                None,
            )
            .await
            .expect("ingest")
        }
    };
    let abruf = |mrid: &'static str| {
        aktivierung(
            mrid,
            ActivationDocType::RedispatchActivation,
            TimeSeriesStatus::Ordered,
            (ANB_MP_ID, MarketRoleType::DataProvider),
            (EIV_MP_ID, MarketRoleType::ResourceProvider),
        )
    };
    let empfange = |mrid: &'static str| {
        let ingest = &ingest;
        let store = &store;
        async move {
            let IngestOutcome::Spawned { process_id, .. } = ingest(abruf(mrid)).await else {
                panic!("{mrid} opened no process");
            };
            let key = eiv::abruf::order_key(ANB_MP_ID, EIV_MP_ID, mrid, 1);
            let state = state_of::<eiv::AbrufWorkflow>(store, tenant_eiv, &key).await;
            let fenster = store
                .as_deadline_store()
                .for_stream(&mako_engine::ids::StreamId::for_process(
                    tenant_eiv,
                    &process_id,
                ))
                .await
                .unwrap()
                .iter()
                .any(|d| d.label() == eiv::abruf::ANTWORTFENSTER_LABEL);
            (state, fenster)
        }
    };

    // No Stammdaten: the case is open, a person decides, the window runs.
    let (state, fenster) = empfange("ACO-OHNE").await;
    let eiv::AbrufState::EntscheidungOffen(akte) = &state else {
        panic!("{state:?}")
    };
    assert!(
        matches!(akte.eingang.fall, eiv::AbrufFall::Ungeklaert { .. }),
        "{akte:?}"
    );
    assert!(fenster, "an undecided activation has no answer window");

    // Sent but not acknowledged: still undecided.
    dispatch_command(
        &eiv_state,
        Akteur::System,
        "redispatch.eiv.stammdaten.senden",
        &serde_json::json!({ "dokument": stammdaten_mit_sr("STAMM-1", true) }),
    )
    .await
    .expect("the Stammdaten are accepted");
    let (state, _) = empfange("ACO-GESENDET").await;
    assert!(
        matches!(&state, eiv::AbrufState::EntscheidungOffen(a) if matches!(a.eingang.fall, eiv::AbrufFall::Ungeklaert { .. })),
        "unacknowledged Stammdaten decided the case: {state:?}"
    );

    // Acknowledged: the Duldungsfall goes to the BTR, with no window.
    let ack = ingest(quittung(
        "ACK-STAMM-1",
        "STAMM-1",
        AckReceivingDocType::ReducedMasterData,
        true,
    ))
    .await;
    assert!(matches!(ack, IngestOutcome::Dispatched { .. }), "{ack:?}");
    let (state, fenster) = empfange("ACO-DULDUNG").await;
    let eiv::AbrufState::AnBtrWeiterzuleiten(akte) = &state else {
        panic!("a Duldungsfall was held for a person: {state:?}")
    };
    assert_eq!(
        akte.eingang.fall,
        eiv::AbrufFall::Duldungsfall {
            btr: vec![BTR_MP_ID.to_owned()]
        }
    );
    assert!(!fenster, "an answer window runs against a Duldungsfall");
    let body = serde_json::json!({ "abruf_mrid": "ACO-DULDUNG", "dokument": aktivierung(
        "ACR-DULDUNG",
        ActivationDocType::ActivationResponse,
        TimeSeriesStatus::Available,
        (EIV_MP_ID, MarketRoleType::ResourceProvider),
        (ANB_MP_ID, MarketRoleType::DataProvider),
    ).replace("ACO-1", "ACO-DULDUNG") });
    assert!(
        dispatch_command(
            &eiv_state,
            Akteur::Person {
                principal: "disponentin".into()
            },
            "redispatch.eiv.abruf.freigeben",
            &body
        )
        .await
        .is_err(),
        "a Rückmeldung zur Umsetzbarkeit was released for a Duldungsfall"
    );

    // Newer acknowledged Stammdaten with A02 make it an Aufforderungsfall.
    dispatch_command(
        &eiv_state,
        Akteur::System,
        "redispatch.eiv.stammdaten.senden",
        &serde_json::json!({ "dokument": stammdaten_mit_sr("STAMM-2", false) }),
    )
    .await
    .expect("the change is accepted");
    ingest(quittung(
        "ACK-STAMM-2",
        "STAMM-2",
        AckReceivingDocType::ReducedMasterData,
        true,
    ))
    .await;
    let (state, fenster) = empfange("ACO-AUFFORDERUNG").await;
    assert!(
        matches!(&state, eiv::AbrufState::EntscheidungOffen(a) if a.eingang.fall == eiv::AbrufFall::Aufforderungsfall),
        "{state:?}"
    );
    assert!(fenster);
}

/// The activation the EIV forwards in the Duldungsfall is addressed to the
/// Betreiber der technischen Ressource (`ReceiverRole` `A21`, ActivationDocument
/// AWT 1.1f S. 7, Prozessschritt 4). No mako workflow serves the BTR, so neither
/// a Netzbetreiber nor an EIV deployment takes it for its own.
#[tokio::test]
async fn an_activation_for_the_btr_opens_no_process_on_either_side() {
    let store = Arc::new(SlateDbStore::open_in_memory().await.expect("store"));
    let an_btr = aktivierung(
        "ACO-BTR",
        ActivationDocType::RedispatchActivation,
        TimeSeriesStatus::Ordered,
        (EIV_MP_ID, MarketRoleType::ResourceProvider),
        (ANB_MP_ID, MarketRoleType::Producer),
    );
    for (tenant, antwortfenster) in [
        (ANB_MP_ID, None),
        (EIV_MP_ID, Some(time::Duration::minutes(10))),
    ] {
        let tenant = TenantId::from_tenant(tenant);
        let dispatcher = EdifactIngestDispatcher::new(
            Arc::clone(&store),
            store.as_snapshot_store(),
            100,
            tenant,
        )
        .with_eiv_antwortfenster(antwortfenster);
        let outcome = makod::redispatch_xml_ingest::dispatch_redispatch_xml(
            &dispatcher,
            an_btr.as_bytes(),
            time::OffsetDateTime::now_utc(),
            None,
        )
        .await
        .expect("ingest");
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    reason: "addressed_to_the_btr_which_no_workflow_serves",
                    ..
                }
            ),
            "{outcome:?}"
        );
    }
}

/// A `StatusRequest_MarketDocument` from the DP to the EIV.
fn statusanfrage(
    mrid: &str,
    typ: redispatch_xml::documents::status_request::StatusRequestDocType,
) -> String {
    use redispatch_xml::documents::status_request::*;
    use redispatch_xml::types::SimpleContent;
    let party = |id: &str| SimpleContent {
        value: id.to_owned(),
        coding_scheme: CodingScheme::Nde,
    };
    xml(StatusRequestMarketDocument {
        m_rid: doc_id(mrid).v,
        doc_type: typ,
        sender_m_rid: party(ANB_MP_ID),
        sender_market_role: StatusRequestSenderRole::DataProvider,
        receiver_m_rid: party(EIV_MP_ID),
        receiver_market_role: StatusRequestReceiverRole::ResourceProvider,
        created_date_time: now().v,
        attributes: vec![],
        mkt_activity_records: vec![],
    })
}

/// The documents that only inform the EIV are recorded, not dead-lettered:
/// the Ergebnisse der Prognosegüteprüfung (`Z12`, ANB → EIV,
/// PlannedResourceScheduleDocument AWT 1.0f S. 3) and the DP's Kommunikationstest
/// (`A60`) and Erreichbarkeitsinformation (`Z15`, StatusRequest AWT 1.1 S. 3).
/// The same `type` from a role the Anwendungstabelle does not name stays
/// skipped.
#[tokio::test]
async fn what_informs_the_eiv_is_recorded() {
    use redispatch_xml::documents::status_request::StatusRequestDocType;
    let store = Arc::new(SlateDbStore::open_in_memory().await.expect("store"));
    let tenant_eiv = TenantId::from_tenant(EIV_MP_ID);
    let eiv_ingest = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_eiv,
    )
    .with_eiv_antwortfenster(Some(time::Duration::minutes(10)));
    let ingest = |xml: String| {
        let d = eiv_ingest.clone();
        async move {
            makod::redispatch_xml_ingest::dispatch_redispatch_xml(
                &d,
                xml.as_bytes(),
                time::OffsetDateTime::now_utc(),
                None,
            )
            .await
            .expect("ingest")
        }
    };
    // The plan turned round: the ANB (A18) sends the EIV (A27) a Z12.
    let ergebnis = plan("PGP-1")
        .replace(r#"<DocumentType v="A14"/>"#, r#"<DocumentType v="Z12"/>"#)
        .replace(EIV_MP_ID, "SENDER")
        .replace(ANB_MP_ID, EIV_MP_ID)
        .replace("SENDER", ANB_MP_ID)
        .replace(r#"<SenderRole v="A27"/>"#, r#"<SenderRole v="A18"/>"#)
        .replace(r#"<ReceiverRole v="A39"/>"#, r#"<ReceiverRole v="A27"/>"#);
    for (wire, art) in [
        (ergebnis.clone(), eiv::EingangsArt::PrognosegueteErgebnis),
        (
            statusanfrage("SR-1", StatusRequestDocType::StatusRequest),
            eiv::EingangsArt::Kommunikationstest,
        ),
        (
            statusanfrage("SR-2", StatusRequestDocType::Erreichbarkeitsinformation),
            eiv::EingangsArt::Erreichbarkeit,
        ),
    ] {
        let IngestOutcome::Spawned {
            workflow_name,
            process_id,
        } = ingest(wire.clone()).await
        else {
            panic!("{art:?} was not recorded");
        };
        assert_eq!(workflow_name, eiv::eingang::WORKFLOW_NAME);
        let again = ingest(wire).await;
        assert!(
            matches!(again, IngestOutcome::Dispatched { process_id: p, .. } if p == process_id),
            "a repeat opened a second record: {again:?}"
        );
        let state = Process::<eiv::EingangWorkflow, Arc<SlateDbStore>>::from_identity(
            Arc::clone(&store),
            mako_engine::ids::ProcessIdentity::new(
                process_id,
                tenant_eiv,
                mako_engine::version::WorkflowId::new(eiv::eingang::WORKFLOW_NAME, "FV2026-02-19"),
            ),
        )
        .state()
        .await
        .unwrap();
        assert!(
            matches!(&state, eiv::EingangState::Empfangen(e) if e.art == art),
            "{state:?}"
        );
    }
    // A Z12 from the DP is no column of the Anwendungstabelle.
    let vom_dp = ergebnis.replace(r#"<SenderRole v="A18"/>"#, r#"<SenderRole v="A39"/>"#);
    let outcome = ingest(vom_dp.replace("PGP-1", "PGP-2")).await;
    assert!(
        matches!(
            outcome,
            IngestOutcome::Skipped {
                reason: "no_eiv_workflow_for_this_document",
                ..
            }
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn an_unaddressed_iftsta_cannot_open_an_activation_for_every_report_from_its_sender() {
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant("rd"),
    );
    let wire = b"UNB+UNOC:3+9900000000003:500+9900000000010:500+261101:0810+1'UNH+1+IFTSTA:D:18A:UN:2.1'BGM+Z03'RFF+Z13:21037'NAD+MS+9900000000003::293'NAD+MR+9900000000010::293'UNT+6+1'UNZ+1+1'";
    let msg = edi_energy::parse(wire).unwrap();
    let received_at = datetime!(2026-11-01 08:10 UTC);
    let outcome = dispatcher
        .dispatch(&msg, "redispatch-aktivierung", 21_037, received_at)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            IngestOutcome::Skipped {
                reason: "refused_at_door",
                ..
            }
        ),
        "{outcome:?}"
    );
    // An operator may accept syntax findings for review; the workflow still requires a key.
    let outcome = dispatcher
        .with_abgewiesene_klassen(&[])
        .dispatch(&msg, "redispatch-aktivierung", 21_037, received_at)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            IngestOutcome::Skipped {
                reason: "no_correlation_key",
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(
        store
            .as_process_registry()
            .lookup_correlated(TenantId::from_tenant("rd"), "9900000000003-21037")
            .await
            .unwrap()
            .is_empty()
    );
}
