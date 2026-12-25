//! The GeLi Gas command doors register the window the Festlegung publishes.
//!
//! - `geli.datenabruf.anfragen`: the GNB answers within ten Werktage of the
//!   Anfrage, but not before the 10. Werktag of the month after the Zeitspanne
//!   ends (GeLi Gas 3.0 Kap. 4.2) — so the Zeitspanne is a required input.
//! - `geli.stornierung.initiieren`: a Stornierung has no window of its own; the
//!   GNB answers within the cancelled message's Antwortfrist, and with no
//!   unanswered message there is nothing to cancel (GeLi Gas 3.0 Kap. 2.7).

use std::sync::Arc;

use mako_engine::deadline::DeadlineStore as _;
use mako_engine::ids::{StreamId, TenantId};

use super::*;

const LF_MP_ID: &str = "9805550000003";
const GNB_MP_ID: &str = "9800357000005";
const MALO_ID: &str = "51238696012";
const MELO_ID: &str = "DE00056266802AO6G56M11SN51G21M24S";

async fn lfg_state() -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let state = CommandsApiState {
        tenant_id: TenantId::from_tenant(LF_MP_ID),
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
                mp_id: LF_MP_ID.into(),
                roles: vec!["LFG".into()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        ),
        configured_marktrollen: vec!["LFG".to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant(LF_MP_ID),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    };
    let record: energy_api::models::electricity::MaloIdentResultPositive =
        serde_json::from_value(serde_json::json!({
            "dataMarketLocation": {
                "maloId": MALO_ID,
                "energyDirection": "consumption",
                "measurementTechnologyClassification": "conventionalMeasuringSystem",
                "optionalChangeForecastBasis": "notPossible",
                "dataMarketLocationProperties": [],
                "dataMarketLocationNetworkOperators": [
                    { "marketPartnerId": GNB_MP_ID, "executionTimeFrom": "2000-01-01T00:00:00Z" }
                ],
                "dataMarketLocationTransmissionSystemOperators": []
            }
        }))
        .expect("MaLo fixture matches the energy-api schema");
    state
        .malo_cache
        .upsert(&record)
        .await
        .expect("seed MaLo cache");
    state
}

/// The deadlines registered for `outcome`'s process.
async fn registered(
    state: &CommandsApiState,
    outcome: &DispatchOutcome,
) -> Vec<mako_engine::deadline::Deadline> {
    let (DispatchOutcome::Spawned { process_id } | DispatchOutcome::Dispatched { process_id }) =
        outcome;
    state
        .store
        .as_deadline_store()
        .for_stream(&StreamId::for_process(state.tenant_id, process_id))
        .await
        .expect("read deadlines")
}

#[tokio::test]
async fn a_datenabruf_without_its_zeitspanne_is_refused() {
    let state = lfg_state().await;
    let refused = dispatch_command(
        &state, mako_engine::envelope::Akteur::System,
        "geli.datenabruf.anfragen",
        &serde_json::json!({ "malo_id": MALO_ID, "melo_id": MELO_ID, "zeitspanne_von": "2026-01-01" }),
    )
    .await;
    assert!(
        matches!(refused, Err(DispatchError::InvalidPayload(ref m)) if m.contains("zeitspanne_bis")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_datenabruf_waits_for_the_tenth_werktag_of_the_following_month() {
    let state = lfg_state().await;
    // The latest Zeitspanne the LF may ask for ends with yesterday's Gastag:
    // its Brennwert exists only from the 10. Werktag of the following month,
    // which is later than ten Werktage from now unless that month is this one.
    let bis = mako_fristen::heute()
        .previous_day()
        .and_then(time::Date::previous_day)
        .expect("calendar date");
    let outcome = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.datenabruf.anfragen",
        &serde_json::json!({
            "malo_id": MALO_ID,
            "melo_id": MELO_ID,
            "zeitspanne_von": bis.to_string(),
            "zeitspanne_bis": bis.to_string(),
        }),
    )
    .await
    .expect("accepted");
    let deadlines = registered(&state, &outcome).await;
    assert_eq!(deadlines.len(), 1, "{deadlines:?}");
    assert_eq!(
        deadlines[0].label(),
        mako_geli_gas::datenabruf::ANTWORT_WINDOW_LABEL
    );
    let monatsende =
        time::Date::from_calendar_date(bis.year(), bis.month(), bis.month().length(bis.year()))
            .expect("calendar date");
    let zehnter = mako_fristen::end_of_day_berlin(mako_fristen::add_werktage(
        monatsende,
        10,
        mako_fristen::HolidayCalendar::BdewMaKo,
    ));
    assert!(
        deadlines[0].due_at() >= zehnter,
        "the answer cannot be due before the 10. WT of the following month"
    );
}

#[tokio::test]
async fn a_gas_quality_order_accepts_only_its_peer_and_complete_period_or_its_refusal() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_engine::outbox::OutboxStore as _;
    let state = lfg_state().await;
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let day = mako_fristen::heute()
        .previous_day()
        .unwrap()
        .previous_day()
        .unwrap();
    let args = serde_json::json!({"malo_id":MALO_ID,"melo_id":MELO_ID,"zeitspanne_von":day.to_string(),"zeitspanne_bis":day.to_string()});
    for rejection in [false, true] {
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.datenabruf.anfragen",
            &args,
        )
        .await
        .unwrap() else {
            unreachable!()
        };
        let orders = state.store.pending_now(20).await.unwrap();
        let number = orders
            .iter()
            .find(|o| o.process_id == process_id && o.message_type.as_ref() == "ORDERS")
            .unwrap()
            .payload["document_id"]
            .as_str()
            .unwrap();
        let (pid, workflow, wire) = if rejection {
            let p = edi_energy::ReleaseRegistry::global()
                .all_profiles()
                .iter()
                .filter(|p| p.anwendungsfall(19103).is_some())
                .max_by_key(|p| p.valid_from())
                .unwrap();
            let wire = String::from_utf8(
                p.skeleton_interchange(
                    p.anwendungsfall(19103).unwrap(),
                    &edi_energy::profile::SkeletonParties {
                        sender: GNB_MP_ID.into(),
                        receiver: LF_MP_ID.into(),
                    },
                )
                .unwrap(),
            )
            .unwrap();
            let wire = wire.replace("AJT+X+G_0015", "AJT+Z15+G_0015");
            let at = wire.find("RFF+ON:").unwrap() + 7;
            let end = at + wire[at..].find('\'').unwrap();
            (
                19103,
                mako_geli_gas::datenabruf::WORKFLOW_NAME,
                format!("{}{number}{}", &wire[..at], &wire[end..]),
            )
        } else {
            let dt = |d| {
                mako_fristen::tagesbeginn_utc(d, mako_fristen::Sparte::Gas)
                    .format(time::macros::format_description!(
                        "[year][month][day][hour][minute]"
                    ))
                    .unwrap()
            };
            let start = dt(day);
            let end = dt(day.next_day().unwrap());
            let items = ["7-0?:52.0.22","7-0?:54.0.20"].into_iter().enumerate().map(|(i,obis)|format!("LIN+{}'PIA+5+{obis}:SRW'QTY+220:1.0'DTM+163:{start}?+00:303'DTM+164:{end}?+00:303'",i+1)).collect::<String>();
            (
                13009,
                mako_geli_gas::mscons::WORKFLOW_NAME,
                format!(
                    "UNH+1+MSCONS:D:04B:UN:2.5'BGM+7+QUALITY+9'DTM+137:{end}?+00:303'RFF+AGI:{number}'RFF+Z13:13009'NAD+MS+{GNB_MP_ID}::332'NAD+MR+{LF_MP_ID}::332'UNS+D'NAD+DP'LOC+172+{MELO_ID}'{items}UNT+21+1'"
                ),
            )
        };
        let receive = async |wire: String| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
                .await
        };
        for foreign in [
            wire.replace(number, "UNISSUED"),
            wire.replace(GNB_MP_ID, "9807317000007"),
        ] {
            assert!(matches!(
                receive(foreign).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
        }
        if !rejection {
            for broken in [
                wire.replace("7-0?:52.0.22", "7-0?:54.0.22"),
                wire.replace(MELO_ID, "DE00056266802AO6G56M11SN51G21M24X"),
            ] {
                assert!(!matches!(
                    receive(broken).await,
                    Ok(IngestOutcome::Dispatched { .. })
                ));
            }
        }
        let result = receive(wire).await.unwrap();
        assert!(
            matches!(result, IngestOutcome::Dispatched{process_id:matched,..} if matched==process_id),
            "{pid}: {result:?}"
        );
    }
}

/// The ORDERS names the Messlokation (ORDERS AHB 1.1b Kap. 4.1.3 `LOC+172`).
#[tokio::test]
async fn a_datenabruf_without_its_messlokation_is_refused() {
    let state = lfg_state().await;
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.datenabruf.anfragen",
        &serde_json::json!({
            "malo_id": MALO_ID,
            "zeitspanne_von": "2026-01-01",
            "zeitspanne_bis": "2026-01-31",
        }),
    )
    .await;
    assert!(
        matches!(refused, Err(DispatchError::InvalidPayload(ref m)) if m.contains("melo_id")),
        "{refused:?}"
    );
}

/// GeLi Gas 3.0 Kap. 4.2: „die in der Vergangenheit liegende Zeitspanne",
/// asked „bis 12 Monate nach dem letzten Tag der betreffenden Zeitspanne".
#[test]
fn a_datenabruf_zeitspanne_lies_in_the_past_and_within_twelve_months() {
    use time::macros::{date, datetime};
    let check = |von, bis, am| zeitspanne_in_der_vergangenheit(von, bis, am).is_ok();
    // Monday 02.11.2026, 09:00 MEZ.
    let am = datetime!(2026-11-02 08:00 UTC);
    assert!(check(date!(2026 - 10 - 01), date!(2026 - 10 - 31), am));
    // Sunday's Gastag runs until Monday 06:00 MEZ — it has ended.
    assert!(check(date!(2026 - 11 - 01), date!(2026 - 11 - 01), am));
    // Today's Gastag has not.
    assert!(!check(date!(2026 - 11 - 02), date!(2026 - 11 - 02), am));
    // At 05:30 MEZ on Monday, Sunday's Gastag has not ended either.
    assert!(!check(
        date!(2026 - 11 - 01),
        date!(2026 - 11 - 01),
        datetime!(2026-11-02 04:30 UTC)
    ));
    // Twelve months after the last day is still in time; the day after is not.
    assert!(check(date!(2025 - 10 - 01), date!(2025 - 11 - 02), am));
    assert!(!check(date!(2025 - 10 - 01), date!(2025 - 11 - 01), am));
    // A Zeitspanne cannot end before it begins.
    assert!(!check(date!(2026 - 10 - 31), date!(2026 - 10 - 01), am));
}

#[tokio::test]
async fn a_stornierung_with_nothing_to_cancel_is_refused() {
    let state = lfg_state().await;
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.stornierung.initiieren",
        &serde_json::json!({ "malo_id": MALO_ID }),
    )
    .await;
    assert!(
        matches!(refused, Err(DispatchError::InvalidPayload(ref m)) if m.contains("Kap. 2.7")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_stornierung_inherits_the_cancelled_messages_window() {
    let state = lfg_state().await;
    let anmeldung = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.lieferbeginn.anmelden",
        &serde_json::json!({
            "malo_id": MALO_ID,
            "process_date": "20261201",
            "transaktionsgrund": "E03",
            "bilanzkreis": "THE0BFH000000001",
            "abrechnungsintervall_monate": 12,
            "haushaltskunde": true,
            "netznutzungsvertrag": "LIEFERANT_NB",
            "netznutzung_zahler": "LIEFERANT",
            "gemeinderabatt_prozent": "0",
            "kunde": {
                "nachname": "Mustermann",
                "anschrift": { "strasse": "Hauptstraße 1", "postleitzahl": "50667",
                               "ort": "Köln", "landescode": "DE" }
            },
            "ablesekarte": {
                "nachname": "Mustermann",
                "anschrift": { "strasse": "Hauptstraße 1", "postleitzahl": "50667",
                               "ort": "Köln", "landescode": "DE" }
            },
        }),
    )
    .await
    .expect("Anmeldung accepted");
    let original = registered(&state, &anmeldung).await;
    let original_due = original
        .iter()
        .find(|d| d.label() == mako_geli_gas::LF_ANMELDUNG_RESPONSE_WINDOW_LABEL)
        .expect("the 44001 Antwortfrist is published")
        .due_at();

    super::geli_lf_anmeldung_tests::deliver_gas_request(&state, 44_001).await;
    let storno = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.stornierung.initiieren",
        &serde_json::json!({ "malo_id": MALO_ID }),
    )
    .await
    .expect("Stornierung accepted");
    let window = registered(&state, &storno).await;
    assert_eq!(window.len(), 1, "{window:?}");
    assert_eq!(
        window[0].label(),
        mako_geli_gas::LF_ANMELDUNG_RESPONSE_WINDOW_LABEL
    );
    assert_eq!(window[0].due_at(), original_due);
}

#[tokio::test]
async fn each_gas_reading_product_matches_its_order_point_period_and_parties() {
    verify_reading_orders(true).await
}

#[tokio::test]
async fn each_electricity_reading_product_matches_its_order_point_period_and_parties() {
    verify_reading_orders(false).await
}

async fn verify_reading_orders(gas: bool) {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::outbox::OutboxStore as _;
    let mut state = lfg_state().await;
    let (lf, operator, command) = if gas {
        (LF_MP_ID, GNB_MP_ID, "geli.readings.request")
    } else {
        ("9900000000001", "9900000000002", "gpke.readings.request")
    };
    if !gas {
        state.parties = Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
                mp_id: lf.into(),
                roles: vec!["LF".into()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        );
        state.configured_marktrollen = vec!["LF".into()];
    }
    let workflow = if gas {
        "geli-gas-mscons"
    } else {
        "gpke-messwerte"
    };
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let sample = |pid, from: &str, to: &str| {
        let p = edi_energy::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.anwendungsfall(pid).is_some())
            .max_by_key(|p| p.valid_from())
            .unwrap();
        String::from_utf8(
            p.skeleton_interchange(
                p.anwendungsfall(pid).unwrap(),
                &edi_energy::profile::SkeletonParties {
                    sender: from.into(),
                    receiver: to.into(),
                },
            )
            .unwrap(),
        )
        .unwrap()
    };
    let products = if gas {
        vec![
            ("Z11", 13008, MALO_ID, "7-20?:99.33.17"),
            ("Z12", 13002, MELO_ID, "7-0?:3.0.0"),
            ("Z35", 13009, MALO_ID, "7-0?:33.86.0"),
            ("Z12", 19102, MELO_ID, ""),
        ]
    } else {
        vec![
            ("Z11", 13018, MELO_ID, "1-1?:1.29.0"),
            ("Z12", 13017, MELO_ID, "1-1?:1.8.0"),
            ("Z35", 13019, MALO_ID, "1-1?:1.9.0"),
            ("Z28", 13016, MALO_ID, "1-1?:1.9.0"),
            ("Z48", 13025, MALO_ID, "1-1?:1.29.0"),
            ("Z12", 19102, MELO_ID, ""),
        ]
    };
    for (product, reply, point, obis) in products {
        let number = format!("ORDER{reply}");
        let mut order = sample(17102, lf, operator);
        order = order[order.find("UNH+").unwrap()..order.find("UNZ+").unwrap()]
            .trim()
            .to_owned();
        order = order
            .replace("DOK17102", &number)
            .replace("IMD++Z11", &format!("IMD++{product}"))
            .replace(MELO_ID, point)
            .replace("DTM+164:202609302200", "DTM+164:202610012200");
        let code = if matches!(product, "Z28" | "Z48") {
            order = order
                .replace("BGM+7+", &format!("BGM+{product}+"))
                .replace(&format!("IMD++{product}'"), "")
                .replace("UNT+14+", "UNT+13+");
            product
        } else {
            "7"
        };
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            command,
            &serde_json::json!({"message":order}),
        )
        .await
        .unwrap() else {
            unreachable!()
        };
        let pending = state.store.pending_now(50).await.unwrap();
        let issued = pending
            .iter()
            .find(|m| m.process_id == process_id && m.message_type.as_ref() == "ORDERS")
            .unwrap();
        let sent = crate::edifact_renderer::render_to_wire_bytes(issued, &state.parties).unwrap();
        let text = String::from_utf8(sent.bytes).unwrap();
        // The order leaves as its 17102 column admits it: an Anforderung the
        // pre-send gate refuses never reaches the MSB or NB.
        let parsed = edi_energy::parse(text.as_bytes()).expect("the sent order parses");
        assert_eq!(
            parsed.detect_pruefidentifikator().ok().map(|p| p.as_u32()),
            Some(17102),
            "{text}"
        );
        let report = parsed
            .validate_on_date(mako_fristen::heute())
            .expect("validation runs");
        assert!(
            report.is_sendable(),
            "{product}/{reply}: the pre-send gate refuses it: {:?}\n{text}",
            report.sending_refusals().collect::<Vec<_>>()
        );
        assert!(text.contains(&format!("BGM+{code}+{number}'")), "{text}");
        let mut wire = sample(reply, operator, lf);
        if reply == 19102 {
            let at = wire.find("RFF+ON:").unwrap() + 7;
            let end = at + wire[at..].find('\'').unwrap();
            wire.replace_range(at..end, &number);
        } else {
            wire = wire
                .replace("RFF+Z13:", &format!("RFF+AGI:{number}'RFF+Z13:"))
                .replace("LOC+172'", &format!("LOC+172+{point}'"))
                .replace("1-1?:1.8.0", obis)
                .replace(MELO_ID, point)
                .replace("41373559241", point)
                .replace("DTM+164:202609302200", "DTM+164:202609302300");
            if reply == 13002 {
                wire = wire.replace("QTY+220:100'", "QTY+220:100'DTM+7:202609302200?+00:303'");
            }
            if reply == 13016 {
                wire = wire.replace(
                    "QTY+220:100'",
                    "QTY+220:100'DTM+163:202609302200?+00:303'DTM+164:202610012200?+00:303'",
                );
            }
            wire = wire.replace("DTM+137:202609302200", "DTM+137:202610022200");
            let start = wire.find("UNH+").unwrap();
            let end = wire.find("UNT+").unwrap();
            let count = wire[start..end].bytes().filter(|b| *b == b'\'').count() + 1;
            let to = end + 4 + wire[end + 4..].find('+').unwrap();
            wire.replace_range(end + 4..to, &count.to_string());
        }
        let receive = async |raw: String| {
            let msg = edi_energy::parse(raw.as_bytes()).unwrap();
            dispatcher
                .dispatch(
                    &msg,
                    if reply == 19102 {
                        "gpke-datenabruf"
                    } else {
                        workflow
                    },
                    reply,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        for broken in [
            wire.replace(&number, "WRONG"),
            wire.replace(operator, "9807317000007"),
        ] {
            assert!(
                !matches!(receive(broken).await, Ok(IngestOutcome::Dispatched { .. })),
                "{reply}"
            );
        }
        if reply != 19102 {
            for broken in [
                wire.replace(point, if point == MALO_ID { MELO_ID } else { MALO_ID }),
                wire.replace("20260930", "20260830"),
            ] {
                assert!(
                    !matches!(receive(broken).await, Ok(IngestOutcome::Dispatched { .. })),
                    "{reply}"
                );
            }
        }
        let outcome = receive(wire.clone()).await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Dispatched{ process_id:matched,.. }) if matched==process_id),
            "{reply}: {outcome:?}"
        );
        if matches!(reply, 13002 | 13017) {
            let request = sample(13006, operator, lf);
            let request = request.replace("REF13006", &format!("DOK{reply}"));
            let cancel = async |wire: String| {
                let msg = edi_energy::parse(wire.as_bytes()).unwrap();
                dispatcher
                    .dispatch(
                        &msg,
                        "gpke-messwerte",
                        13006,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await
            };
            for wrong in [
                request.replace(&format!("DOK{reply}"), "UNKNOWN"),
                request.replace(operator, "9807317000007"),
                request.replace("BGM+7+", "BGM+Z28+"),
            ] {
                assert!(!matches!(
                    cancel(wrong).await,
                    Ok(IngestOutcome::Spawned { .. })
                ));
            }
            let result = cancel(request.clone()).await;
            assert!(
                matches!(result, Ok(IngestOutcome::Spawned { .. })),
                "{reply} cancellation: {result:?}"
            );
            assert!(matches!(
                cancel(request.replace("DOK13006", "SECOND")).await,
                Ok(IngestOutcome::Skipped {
                    reason: "original_already_cancelled",
                    ..
                })
            ));
        }
        assert!(!matches!(
            receive(wire).await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
    }
}
