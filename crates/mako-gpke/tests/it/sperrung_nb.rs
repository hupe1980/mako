//! The NB side of the Sperrprozess, step by step in the Sparte Strom.
//!
//! BK6-24-174 GPKE Teil 2 Kap. 3.5.1–3.5.3, S. 103–115; codes from EBD 4.3
//! Kap. 6.12–6.14. `mako-geli-gas` runs the same workflow and tests what Gas
//! decides.

use mako_engine::{
    ids::DeadlineId,
    outbox::PendingOutbox,
    payload::{
        Einzelkosten, IftstaPayload, Kostenspanne, OrdrspPayload, OutboundPayload as _,
        RestorationHours, SupplierOrderTiming,
    },
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{EventPayload as _, OccupiesBusinessKey as _, Workflow as _},
};
use mako_gpke::sperrung::{
    ANTWORT_WINDOW_LABEL, Ausfuehrung, GpkeSperrungWorkflow, STORNIERUNG_WINDOW_LABEL,
    SperrungNbCommand, SperrungNbEvent, SperrungNbState, StatusKopie, Treffpunkt, Vorgaben,
};
use time::macros::datetime;

const LF: &str = "4012345000023";
const NB: &str = "9900357000004";
const MSB: &str = "9900357000011";
const MALO: &str = "51238696012";

/// A process folded from its events, with the last step's output at hand.
#[derive(Default)]
struct Prozess {
    state: SperrungNbState,
    events: Vec<SperrungNbEvent>,
    outbox: Vec<PendingOutbox>,
}

impl Prozess {
    fn tue(&mut self, command: SperrungNbCommand) -> Result<&mut Self, String> {
        let out = GpkeSperrungWorkflow::handle(&self.state, command).map_err(|e| e.to_string())?;
        self.state = out
            .events
            .iter()
            .fold(std::mem::take(&mut self.state), GpkeSperrungWorkflow::apply);
        self.events = out.events;
        self.outbox = out.outbox;
        Ok(self)
    }

    /// An order of `pid`, valid and unanswered.
    fn offen(pid: u32) -> Self {
        let mut p = Self::default();
        p.tue(auftrag(pid, "LF-1", vec![])).expect("order");
        p
    }

    /// An order the NB has confirmed.
    fn bestaetigt(pid: u32) -> Self {
        let mut p = Self::offen(pid);
        p.tue(antwort(if pid == 17115 { "A08" } else { "A03" }))
            .expect("confirmation");
        p
    }

    fn notiz(&self, kind: &str) -> &serde_json::Value {
        let mut found = self.outbox.iter().filter(|m| &*m.message_type == kind);
        let notiz = found.next().unwrap_or_else(|| panic!("no {kind}"));
        assert!(found.next().is_none(), "one {kind} per step");
        &notiz.payload
    }

    fn ordrsp(&self) -> OrdrspPayload {
        let message = self
            .outbox
            .iter()
            .find(|m| &*m.message_type == "ORDRSP")
            .expect("ORDRSP");
        assert_eq!(&*message.recipient, LF);
        OrdrspPayload::from_payload(&message.payload).expect("typed ORDRSP")
    }

    fn iftsta(&self) -> Vec<(String, IftstaPayload)> {
        self.outbox
            .iter()
            .filter(|m| &*m.message_type == "IFTSTA")
            .map(|m| {
                (
                    m.recipient.to_string(),
                    IftstaPayload::from_payload(&m.payload).expect("typed IFTSTA"),
                )
            })
            .collect()
    }

    fn arten(&self) -> Vec<&str> {
        self.outbox.iter().map(|m| &*m.message_type).collect()
    }
}

fn pid(n: u32) -> Pruefidentifikator {
    Pruefidentifikator::const_new(n)
}

fn vorgaben() -> Vorgaben {
    Vorgaben {
        timing: Some(SupplierOrderTiming::EarliestStart(
            datetime!(2027-01-11 07:00 UTC),
        )),
        treffpunkt: Some(Treffpunkt {
            ort: Some("Musterstadt".into()),
            ..Treffpunkt::default()
        }),
        hinweis: Some("Zählerraum im Keller".into()),
    }
}

fn auftrag(order: u32, message_ref: &str, errors: Vec<String>) -> SperrungNbCommand {
    SperrungNbCommand::ReceiveSperrung {
        document_number: "ORD-1".into(),
        content_digest: "digest".into(),
        pid: pid(order),
        sender: MarktpartnerCode::new(LF),
        receiver: MarktpartnerCode::new(NB),
        location_id: MaLo::new(MALO),
        document_date: Some(datetime!(2027-01-04 09:00 UTC)),
        message_ref: MessageRef::new(message_ref),
        vorgaben: Box::new(vorgaben()),
        validation_passed: errors.is_empty(),
        validation_errors: errors,
    }
}

fn antwort(code: &str) -> SperrungNbCommand {
    antwort_mit(code, None, None)
}

fn antwort_mit(
    code: &str,
    freitext: Option<&str>,
    kosten: Option<Einzelkosten>,
) -> SperrungNbCommand {
    SperrungNbCommand::SendAntwort {
        code: code.into(),
        freitext: freitext.map(str::to_owned),
        kosten,
        message_ref: MessageRef::new("NB-ORDRSP-1"),
    }
}

fn stornierung(document_number: &str) -> SperrungNbCommand {
    stornierung_am(document_number, datetime!(2027-01-05 09:00 UTC))
}

fn stornierung_am(document_number: &str, received_at: time::OffsetDateTime) -> SperrungNbCommand {
    SperrungNbCommand::ReceiveStornierung {
        pid: pid(39000),
        document_number: document_number.into(),
        sender: MarktpartnerCode::new(LF),
        message_ref: MessageRef::new("LF-STORNO"),
        received_at,
    }
}

fn stornierungsantwort(code: &str) -> SperrungNbCommand {
    SperrungNbCommand::SendStornierungsantwort {
        code: code.into(),
        message_ref: MessageRef::new("NB-ORDRSP-2"),
    }
}

fn meldung(outcome: Ausfuehrung, msb: bool) -> SperrungNbCommand {
    SperrungNbCommand::ReportAusfuehrung {
        outcome,
        message_ref: MessageRef::new("NB-IFTSTA-LF"),
        msb: msb.then(|| StatusKopie {
            mp_id: MarktpartnerCode::new(MSB),
            message_ref: MessageRef::new("NB-IFTSTA-MSB"),
        }),
    }
}

fn ausgefuehrt(code: &str) -> Ausfuehrung {
    Ausfuehrung::Executed {
        completed_at: datetime!(2027-01-11 09:30 UTC),
        code: code.into(),
        note: Some("Plombe 4711".into()),
    }
}

fn gescheitert(code: &str) -> Ausfuehrung {
    Ausfuehrung::Failed {
        code: code.into(),
        reason: "Zugang verweigert".into(),
    }
}

fn ablauf(label: &str) -> SperrungNbCommand {
    SperrungNbCommand::TimeoutExpired {
        deadline_id: DeadlineId::new(),
        label: label.into(),
    }
}

// ── The order ─────────────────────────────────────────────────────────────────

#[test]
fn a_valid_order_is_announced_with_everything_the_field_work_needs() {
    let p = Prozess::offen(17115);
    assert_eq!(p.state.label(), "ValidationPassed");
    assert!(p.state.occupies_business_key());
    assert_eq!(p.arten(), ["ProcessInitiated", "APERAK"]);
    let notiz = p.notiz("ProcessInitiated");
    for (key, want) in [
        ("pid", serde_json::json!(17115)),
        ("malo_id", serde_json::json!(MALO)),
        ("sparte", serde_json::json!("STROM")),
        ("own_mp_id", serde_json::json!(NB)),
        ("own_role", serde_json::json!("NB")),
        ("partner_mp_id", serde_json::json!(LF)),
        ("order_reference", serde_json::json!("ORD-1")),
        ("document_date", serde_json::json!("2027-01-04T09:00:00Z")),
        ("fruehestens_am", serde_json::json!("2027-01-11T07:00:00Z")),
        ("hinweis", serde_json::json!("Zählerraum im Keller")),
        ("treffpunkt", serde_json::json!({ "ort": "Musterstadt" })),
    ] {
        assert_eq!(notiz[key], want, "{key}");
    }
    assert!(notiz.get("ausfuehrung_am").is_none(), "one key per fact");
}

#[test]
fn each_timing_has_its_own_key() {
    for (timing, key) in [
        (
            SupplierOrderTiming::CourtAppointment(datetime!(2027-01-11 08:00 UTC)),
            "ausfuehrung_am",
        ),
        (
            SupplierOrderTiming::EarliestStart(datetime!(2027-01-11 08:00 UTC)),
            "fruehestens_am",
        ),
        (
            SupplierOrderTiming::Restore(RestorationHours::WorkingHours),
            "arbeitszeit",
        ),
    ] {
        let mut command = auftrag(17115, "LF-1", vec![]);
        let SperrungNbCommand::ReceiveSperrung { vorgaben, .. } = &mut command else {
            unreachable!()
        };
        vorgaben.timing = Some(timing);
        let mut p = Prozess::default();
        p.tue(command).expect("order");
        let notiz = p.notiz("ProcessInitiated").as_object().expect("object");
        let keys: Vec<_> = ["ausfuehrung_am", "fruehestens_am", "arbeitszeit"]
            .into_iter()
            .filter(|k| notiz.contains_key(*k))
            .collect();
        assert_eq!(keys, [key]);
    }
}

#[test]
fn an_order_failing_its_ahb_check_ends_with_an_aperak_and_no_notice() {
    let mut p = Prozess::default();
    p.tue(auftrag(17115, "LF-1", vec!["DTM+137 fehlt".into()]))
        .expect("recorded");
    assert_eq!(p.arten(), ["APERAK"]);
    assert_eq!(p.outbox[0].caused_by_event_index, 1);
    assert!(p.state.is_terminal() && !p.state.occupies_business_key());
    assert!(p.tue(antwort("A08")).is_err(), "nothing left to answer");
    assert!(p.tue(stornierung("ST-1")).is_err());
}

#[test]
fn a_redelivery_is_recorded_and_answers_nothing() {
    let mut p = Prozess::bestaetigt(17115);
    p.tue(auftrag(17115, "LF-2", vec![])).expect("redelivery");
    assert!(matches!(
        p.events[..],
        [SperrungNbEvent::Redelivered { .. }]
    ));
    assert!(p.outbox.is_empty());
    assert_eq!(p.state.label(), "Bestaetigt");

    let mut other = auftrag(17115, "LF-3", vec![]);
    let SperrungNbCommand::ReceiveSperrung { content_digest, .. } = &mut other else {
        unreachable!()
    };
    *content_digest = "another".into();
    assert!(p.tue(other).is_err(), "a different order is no redelivery");
}

#[test]
fn the_anfrage_to_the_msb_is_no_order_to_the_nb() {
    assert!(
        Prozess::default()
            .tue(auftrag(17116, "LF-1", vec![]))
            .is_err()
    );
}

// ── The answer to the order ───────────────────────────────────────────────────

#[test]
fn a_confirmation_names_its_tree_and_leaves_the_act_owed() {
    for (order, code, tree, document_code) in [
        (17115, "A08", "E_0470", "Z51"),
        (17117, "A03", "E_0497", "Z52"),
    ] {
        let mut p = Prozess::offen(order);
        p.tue(antwort(code)).expect("confirmation");
        let ordrsp = p.ordrsp();
        assert_eq!(ordrsp.pid, Some(19116));
        assert_eq!(ordrsp.document_code.as_deref(), Some(document_code));
        assert_eq!(ordrsp.order_reference.as_deref(), Some("ORD-1"));
        assert_eq!(ordrsp.antwort_code.as_deref(), Some(code));
        assert_eq!(ordrsp.antwort_codeliste.as_deref(), Some(tree));
        assert_eq!(ordrsp.antwort_freitext, None);
        assert_eq!(p.notiz("ProcessAnswered")["pid"], order);
        let stated = p.events[0].antwort().expect("answer code");
        assert_eq!(
            (stated.code.as_str(), stated.codeliste.as_deref()),
            (code, Some(tree))
        );
        assert_eq!(p.state.label(), "Bestaetigt");
        assert!(p.state.occupies_business_key(), "the act is still owed");
        assert!(p.tue(antwort(code)).is_err(), "one answer per order");
    }
}

#[test]
fn a_refusal_ends_the_process_and_states_a_reason_where_the_tree_asks_for_one() {
    let mut p = Prozess::offen(17115);
    for (code, freitext) in [
        ("A99", None),
        ("A99", Some("  ")),
        ("A08", Some("unnötig")),
        ("Z99", None),
    ] {
        assert!(
            p.tue(antwort_mit(code, freitext, None)).is_err(),
            "{code} with {freitext:?}"
        );
    }
    p.tue(antwort_mit("A99", Some("Netzanschluss getrennt"), None))
        .expect("refusal");
    let ordrsp = p.ordrsp();
    assert_eq!(ordrsp.pid, Some(19117));
    assert_eq!(
        ordrsp.antwort_freitext.as_deref(),
        Some("Netzanschluss getrennt")
    );
    assert_eq!(p.notiz("ProcessCompleted")["outcome"], "rejected");
    assert_eq!(p.state.label(), "Abgelehnt");
    assert!(p.state.is_terminal() && !p.state.occupies_business_key());
    assert!(p.tue(meldung(ausgefuehrt("A07"), false)).is_err());
}

/// ORDRSP AHB 1.1b Kap. 4.3.1: `A09` announces individual costs, and the
/// message carries them.
#[test]
fn individual_costs_ride_with_a09_alone() {
    let kosten = |min: &str, max: &str| Einzelkosten {
        beschreibung: "Tiefbau".into(),
        spanne: Some(Kostenspanne {
            mindestbetrag: min.into(),
            hoechstbetrag: max.into(),
        }),
    };
    let mut p = Prozess::offen(17115);
    assert!(p.tue(antwort("A09")).is_err(), "A09 without costs");
    assert!(
        p.tue(antwort_mit("A08", None, Some(kosten("100", "200"))))
            .is_err(),
        "costs beside another code"
    );
    assert!(
        p.tue(antwort_mit("A09", None, Some(kosten("200", "100"))))
            .is_err(),
        "a range upside down"
    );
    p.tue(antwort_mit("A09", None, Some(kosten("100", "200"))))
        .expect("A09 with costs");
    assert_eq!(p.ordrsp().einzelkosten, Some(kosten("100", "200")));
}

// ── The outcome ───────────────────────────────────────────────────────────────

/// IFTSTA AHB 2.1 Kap. 7.2: `STS` category, status and code; `DTM+293` beside
/// an executed act; the remark beside exactly the codes that require it.
#[test]
fn every_outcome_is_reported_to_the_lf_with_its_status() {
    let verweigert = Ausfuehrung::Refused {
        code: "A01".into(),
        reason: "MSB lehnt ab".into(),
    };
    for (order, outcome, sts, tree, bemerkung, state, verdict) in [
        (
            17115,
            ausgefuehrt("A07"),
            ("Z37", "Z14"),
            "E_0472",
            None,
            "Ausgefuehrt",
            "executed",
        ),
        (
            17115,
            gescheitert("A01"),
            ("Z37", "Z13"),
            "E_0472",
            None,
            "Gescheitert",
            "failed",
        ),
        (
            17115,
            gescheitert("A04"),
            ("Z37", "Z13"),
            "E_0472",
            Some("Zugang verweigert"),
            "Gescheitert",
            "failed",
        ),
        (
            17115,
            verweigert,
            ("Z37", "Z32"),
            "E_0501",
            Some("MSB lehnt ab"),
            "Verweigert",
            "refused",
        ),
        (
            17117,
            ausgefuehrt("A01"),
            ("Z38", "Z14"),
            "E_0499",
            None,
            "Ausgefuehrt",
            "executed",
        ),
        (
            17117,
            gescheitert("A02"),
            ("Z38", "Z13"),
            "E_0499",
            Some("Zugang verweigert"),
            "Gescheitert",
            "failed",
        ),
    ] {
        let mut p = Prozess::bestaetigt(order);
        let done = verdict == "executed";
        p.tue(meldung(outcome.clone(), true)).expect("report");
        let iftsta = p.iftsta();
        assert_eq!(
            iftsta.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>(),
            if done { vec![LF, MSB] } else { vec![LF] },
            "{order} {outcome:?}: the MSB hears of a success alone"
        );
        for (recipient, message) in &iftsta {
            assert_eq!(message.pid, 21039);
            assert_eq!(message.receiver.as_ref(), Some(recipient));
            assert_eq!(message.malo.as_deref(), Some(MALO));
            assert_eq!(message.sts_kategorie.as_deref(), Some(sts.0));
            assert_eq!(message.sts_code.as_deref(), Some(sts.1));
            assert_eq!(message.antwort_code.as_deref(), Some(outcome.code()));
            assert_eq!(message.antwort_codeliste.as_deref(), Some(tree));
            assert_eq!(message.bemerkung.as_deref(), bemerkung);
            assert_eq!(message.fertigstellung.is_some(), done);
        }
        let notiz = p.notiz("ProcessCompleted");
        assert_eq!(notiz["outcome"], verdict);
        assert_eq!(
            notiz.get("completed_at"),
            done.then(|| serde_json::json!("2027-01-11T09:30:00Z"))
                .as_ref()
        );
        assert_eq!(
            notiz.get("msb_mp_id"),
            done.then(|| serde_json::json!(MSB)).as_ref()
        );
        assert_eq!(p.state.label(), state);
        assert!(p.state.is_terminal());
        assert!(p.tue(meldung(outcome, false)).is_err(), "reported once");
    }
}

#[test]
fn an_outcome_its_tree_does_not_publish_is_refused() {
    let mut p = Prozess::bestaetigt(17115);
    let ohne_grund = Ausfuehrung::Failed {
        code: "A01".into(),
        reason: " ".into(),
    };
    for outcome in [
        ausgefuehrt("A01"),
        gescheitert("A07"),
        gescheitert("A99"),
        ohne_grund,
    ] {
        assert!(
            p.tue(meldung(outcome.clone(), false)).is_err(),
            "{outcome:?}"
        );
    }
    let mut p = Prozess::bestaetigt(17117);
    let verweigert = Ausfuehrung::Refused {
        code: "A01".into(),
        reason: "MSB lehnt ab".into(),
    };
    assert!(
        p.tue(meldung(verweigert, false)).is_err(),
        "the MSB's refusal concerns a Sperrung alone"
    );
}

#[test]
fn no_outcome_before_the_answer() {
    assert!(
        Prozess::offen(17115)
            .tue(meldung(ausgefuehrt("A07"), false))
            .is_err()
    );
}

#[test]
fn the_msbs_answer_is_recorded_and_decides_nothing() {
    let mut p = Prozess::offen(17115);
    p.tue(SperrungNbCommand::ReceiveMsbAntwort {
        pid: pid(19118),
        is_confirmed: true,
        message_ref: MessageRef::new("MSB-1"),
    })
    .expect("recorded");
    assert_eq!(p.state.label(), "ValidationPassed");
    assert!(
        p.tue(SperrungNbCommand::ReceiveMsbAntwort {
            pid: pid(19116),
            is_confirmed: true,
            message_ref: MessageRef::new("MSB-2"),
        })
        .is_err(),
        "19116 is the NB's own answer"
    );
}

// ── The Stornierung ───────────────────────────────────────────────────────────

/// EBD 4.3 `E_0468`: which codes answer a Stornierung depends on the order and
/// on what became of it.
#[test]
fn a_stornierung_is_answered_by_what_became_of_the_order() {
    type Vorher = fn() -> Prozess;
    let abgelehnt: Vorher = || {
        let mut p = Prozess::offen(17115);
        p.tue(antwort_mit("A99", Some("Grund"), None))
            .expect("refusal");
        p
    };
    let getan: Vorher = || {
        let mut p = Prozess::bestaetigt(17115);
        p.tue(meldung(ausgefuehrt("A07"), false)).expect("done");
        p
    };
    let entsperrt: Vorher = || {
        let mut p = Prozess::bestaetigt(17117);
        p.tue(meldung(ausgefuehrt("A01"), false)).expect("done");
        p
    };
    let cases: [(&str, Vorher, &[&str]); 6] = [
        (
            "unanswered",
            || Prozess::offen(17115),
            &["A03", "A04", "A05"],
        ),
        (
            "confirmed",
            || Prozess::bestaetigt(17115),
            &["A03", "A04", "A05"],
        ),
        ("refused", abgelehnt, &["A06"]),
        ("disconnected", getan, &["A05"]),
        (
            "Entsperrauftrag",
            || Prozess::bestaetigt(17117),
            &["A01", "A02"],
        ),
        ("reconnected", entsperrt, &["A02"]),
    ];
    for (name, vorher, erlaubt) in cases {
        for code in ["A01", "A02", "A03", "A04", "A05", "A06", "A07"] {
            let mut p = vorher();
            let stand = p.state.label();
            p.tue(stornierung("ST-1")).expect("received");
            assert_eq!(p.notiz("ProcessInitiated")["pid"], 39000);
            assert!(!p.state.is_terminal(), "{name}: an answer is owed");
            let ok = p.tue(stornierungsantwort(code)).is_ok();
            assert_eq!(ok, erlaubt.contains(&code), "{name} {code}");
            if !ok {
                continue;
            }
            let ordrsp = p.ordrsp();
            let zustimmung = matches!(code, "A01" | "A03" | "A04");
            assert_eq!(ordrsp.pid, Some(if zustimmung { 19128 } else { 19129 }));
            assert_eq!(ordrsp.korrelation_ref.as_deref(), Some("ST-1"));
            assert_eq!(ordrsp.order_reference, None);
            assert_eq!(ordrsp.antwort_codeliste.as_deref(), Some("E_0468"));
            if zustimmung {
                assert_eq!(p.state.label(), "Storniert");
                assert_eq!(p.notiz("ProcessCompleted")["outcome"], "cancelled");
                assert!(p.state.is_terminal());
            } else {
                assert_eq!(p.state.label(), stand, "{name}: the order stands");
                let notiz = p.notiz("ProcessAnswered");
                assert_eq!(notiz["pid"], 39000);
                assert!(notiz["order_pid"].is_u64());
            }
        }
    }
}

/// EBD 4.3 Kap. 6.14.1, S. 250–251, Prüfschritt 4: `A03` answers a Stornierung
/// received at latest the day before the fixed Sperrtermin, `A04` a later one.
/// The day is the Berlin calendar day, so 23:30 UTC in winter is the next one.
#[test]
fn a_fixed_sperrtermin_decides_between_a03_and_a04() {
    let termin = datetime!(2027-01-11 08:00 UTC);
    for (eingang, erlaubt) in [
        (datetime!(2027-01-10 22:30 UTC), &["A03", "A05"]),
        (datetime!(2027-01-10 23:30 UTC), &["A04", "A05"]),
        (datetime!(2027-01-11 07:00 UTC), &["A04", "A05"]),
    ] {
        for code in ["A03", "A04", "A05"] {
            let mut command = auftrag(17115, "LF-1", vec![]);
            let SperrungNbCommand::ReceiveSperrung { vorgaben, .. } = &mut command else {
                unreachable!()
            };
            vorgaben.timing = Some(SupplierOrderTiming::CourtAppointment(termin));
            let mut p = Prozess::default();
            p.tue(command).expect("order");
            p.tue(antwort("A08")).expect("confirmation");
            p.tue(stornierung_am("ST-1", eingang)).expect("received");
            assert_eq!(
                p.tue(stornierungsantwort(code)).is_ok(),
                erlaubt.contains(&code),
                "{code} for a Stornierung of {eingang}"
            );
        }
    }
}

/// A confirmed Stornierung of an attempt that failed ends no process a second
/// time: its outcome is reported already.
#[test]
fn withdrawing_a_failed_order_completes_it_once() {
    let mut p = Prozess::bestaetigt(17115);
    p.tue(meldung(gescheitert("A01"), false)).expect("failed");
    p.tue(stornierung("ST-1")).expect("received");
    p.tue(stornierungsantwort("A03")).expect("confirmed");
    assert_eq!(p.arten(), ["ORDRSP", "ProcessAnswered"]);
    assert_eq!(p.state.label(), "Storniert");
}

#[test]
fn one_stornierung_is_open_at_a_time_and_only_from_the_orders_lf() {
    let mut p = Prozess::bestaetigt(17115);
    let mut fremd = stornierung("ST-1");
    let SperrungNbCommand::ReceiveStornierung { sender, .. } = &mut fremd else {
        unreachable!()
    };
    *sender = MarktpartnerCode::new("9900357000028");
    assert!(p.tue(fremd).is_err());
    assert!(p.tue(stornierungsantwort("A03")).is_err(), "none received");

    p.tue(stornierung("ST-1")).expect("received");
    p.tue(stornierung("ST-1")).expect("redelivered");
    assert!(p.outbox.is_empty());
    assert!(p.tue(stornierung("ST-2")).is_err(), "ST-1 is unanswered");
    p.tue(stornierungsantwort("A05")).expect("refused");
    p.tue(stornierung("ST-2")).expect("a new Stornierung");
    p.tue(stornierungsantwort("A03")).expect("confirmed");
    assert!(p.tue(stornierung("ST-3")).is_err(), "already withdrawn");
}

// ── The windows ───────────────────────────────────────────────────────────────

/// A lapse is a breach the operator sees; the late answer is still given and
/// lifts it.
#[test]
fn each_window_lapses_once_and_the_late_answer_lifts_it() {
    let mut p = Prozess::offen(17115);
    p.tue(ablauf(STORNIERUNG_WINDOW_LABEL)).expect("no-op");
    assert!(p.events.is_empty(), "no Stornierung, no window");
    p.tue(stornierung("ST-1")).expect("received");

    for label in [ANTWORT_WINDOW_LABEL, STORNIERUNG_WINDOW_LABEL] {
        p.tue(ablauf(label)).expect("lapse");
        assert_eq!(p.events.len(), 1, "{label}");
        p.tue(ablauf(label)).expect("no-op");
        assert!(p.events.is_empty(), "{label} lapses once");
    }
    assert!(!p.state.is_terminal() && p.state.occupies_business_key());

    p.tue(stornierungsantwort("A05")).expect("late answer");
    assert!(
        matches!(&p.state, SperrungNbState::FristAbgelaufen { label, .. }
            if label == ANTWORT_WINDOW_LABEL),
        "the order's own answer is still owed: {:?}",
        p.state
    );
    p.tue(antwort("A08")).expect("late answer");
    assert_eq!(p.state.label(), "Bestaetigt");
    p.tue(ablauf(ANTWORT_WINDOW_LABEL)).expect("no-op");
    assert!(p.events.is_empty(), "an answered order lapses no more");
}

/// Deadlines are never cancelled: the one of an answered Stornierung fires
/// while the next one waits, and must neither announce a breach that has not
/// happened nor spend the lapse of the one that waits.
#[test]
fn the_deadline_of_an_answered_stornierung_does_not_lapse_the_next() {
    use mako_engine::{
        deadline::Deadline,
        ids::{ProcessId, StreamId, TenantId},
        version::WorkflowId,
    };
    let erste = datetime!(2027-01-05 09:00 UTC);
    let zweite = datetime!(2027-01-08 09:00 UTC);
    let frist = |eingang| {
        Deadline::new(
            StreamId::new("process/stadtwerk/1"),
            ProcessId::new(),
            TenantId::from_tenant("stadtwerk"),
            WorkflowId::new("gpke-sperrung", "FV2026-10-01"),
            STORNIERUNG_WINDOW_LABEL,
            mako_fristen::antwort::operator_window(39000, eingang).deadline,
        )
    };
    assert!(frist(erste).due_at() < frist(zweite).due_at());

    let mut p = Prozess::bestaetigt(17115);
    p.tue(stornierung_am("ST-1", erste)).expect("received");
    assert!(GpkeSperrungWorkflow::on_deadline(&frist(erste), &p.state).is_some());
    p.tue(stornierungsantwort("A05")).expect("refused");
    p.tue(stornierung_am("ST-2", zweite)).expect("received");
    assert!(GpkeSperrungWorkflow::on_deadline(&frist(erste), &p.state).is_none());
    let lapse = GpkeSperrungWorkflow::on_deadline(&frist(zweite), &p.state).expect("its own");
    p.tue(lapse).expect("lapse");
    assert_eq!(p.events.len(), 1);
}

/// The label names the process, never a duration: the window is the Werktag
/// deadline `mako_fristen::antwort` resolves.
#[test]
fn the_labels_name_the_process() {
    for label in [ANTWORT_WINDOW_LABEL, STORNIERUNG_WINDOW_LABEL] {
        assert!(label.starts_with("gpke-sperrung-"), "{label}");
        assert!(!label.contains(|c: char| c.is_ascii_digit()), "{label}");
    }
}
