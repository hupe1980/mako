//! The typed decision view over one approval-queue entry — what the operator
//! Desk shows a person deciding a „Freigabe".
//!
//! [`ApprovalQueueEntry`](crate::pg::approval::ApprovalQueueEntry) carries
//! the `makod` command bodies an approval or a refusal is dispatched with; this
//! view carries what a person needs to decide and nothing that is only
//! plumbing. Every Antwortcode in it is read inside
//! the Entscheidungsbaum that publishes it, with that tree's own wording
//! ([`mako_pruefung::codes::lookup`]): a bare code means nothing, `A02` is four
//! unrelated refusals across `E_0607`, `E_0622`, `E_0249` and `E_0250`.

use std::collections::BTreeMap;

use rmcp::schemars;
use schemars::JsonSchema;
use serde::Serialize;
use utoipa::ToSchema;

use crate::pg::approval::{ApprovalQueueEntry, QueueStatus, fehlende_fakten};
use mako_pruefung::codes::{self, Cluster};

macro_rules! approval_reason_codes {
    ($($(#[$doc:meta])* $variant:ident => $wire:tt,)+) => {
        /// Why an entry needs a person, as a stable code. The sentence a person
        /// reads is the reader's own: the Desk holds one per code and language.
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize, JsonSchema, ToSchema,
        )]
        pub enum ApprovalReasonCode {
            $($(#[$doc])* #[serde(rename = $wire)] $variant,)+
        }

        impl ApprovalReasonCode {
            /// Every code, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The wire literal.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }
        }
    };
}

approval_reason_codes! {
    /// The check confirms; `auto_accept` / `auto_respond` leaves the sending to a person.
    AcceptHeld => "accept_held",
    /// The check refuses; `auto_reject` / `auto_respond` leaves the sending to a person.
    RefusalHeld => "refusal_held",
    /// An affiliated supplier's request takes no faster path than another's (§ 20 Abs. 1 EnWG).
    AffiliateHeld => "affiliate_held",
    /// A Lieferantenwechsel on a Marktlokation whose Letztverbraucher is its own Netznutzer.
    SelfSupplierHeld => "self_supplier_held",
    /// An Ersatz-/Grundversorgung answer waits for its own opt-in.
    FallbackSupplyHeld => "fallback_supply_held",
    /// The answer is decided and lacks a fact the message must state; `finding` names it.
    AnswerFactMissing => "answer_fact_missing",
    /// The Bestätigung states Stammdaten of the Messlokation a person supplies.
    DeviceMasterDataRequired => "device_master_data_required",
    /// The Entscheidungsbaum `ebd` ends without an answer; `finding` is what it found.
    CheckUndecided => "check_undecided",
    /// The Entscheidungsbaum asks the LFA again although an answer is on record.
    InquiryRepeated => "inquiry_repeated",
    /// The Entscheidungsbaum of an Abmeldung asks for an inquiry it does not publish.
    InquiryUnexpected => "inquiry_unexpected",
    /// A REQOTE waits for a priced offer.
    QuoteRequested => "quote_requested",
    /// Two Anmeldungen compete and their order of receipt is open.
    ApplicationReceiptOrderUnresolved => "application_receipt_order_unresolved",
    /// The confirmed Tranche has no Tranchen-ID yet.
    TrancheAllocationMissing => "tranche_allocation_missing",
    /// The Tranche and its share on the Zuordnungsbeginn are unknown.
    TrancheAssignmentUnresolved => "tranche_assignment_unresolved",
    /// The Tranchengröße of the Anmeldung is unknown.
    TranchePercentageUnresolved => "tranche_percentage_unresolved",
    /// One supplier holds several Tranchen, so its answer names none of them.
    TrancheInquiryAmbiguous => "tranche_inquiry_ambiguous",
    /// Every incumbent and share belongs in one joint Information.
    TrancheNoticeRoster => "tranche_notice_roster",
    /// Another open Anmeldung competes for the Tranche.
    TrancheCompetingRegistration => "tranche_competing_registration",
    /// Several suppliers are assigned on the Zuordnungsbeginn.
    SupplierAssignmentAmbiguous => "supplier_assignment_ambiguous",
    /// The incumbent's Lieferende is not established.
    SupplierEndUnresolved => "supplier_end_unresolved",
    /// A Verpflichtungsanfrage without its Zuordnungsende.
    AssignmentEndMissing => "assignment_end_missing",
    /// Whether the gMSB takes over or the MSBA stays obliged.
    DefaultOperatorChoice => "default_operator_choice",
    /// The message carries no Zuordnungsbeginn or -ende.
    ProcessDateMissing => "process_date_missing",
    /// The message names no Messlokation; `device` is the meter number it does name.
    MeterLocationMissing => "meter_location_missing",
    /// The MSB lifts its future Zuordnung, on `date`.
    AssignmentRevocation => "assignment_revocation",
    /// The Ablehnung has to state a Kündigungsfrist nobody recorded.
    NoticePeriodMissing => "notice_period_missing",
    /// No Entscheidungsbaum answers this message automatically.
    NoCheckRule => "no_check_rule",
    /// An ESA order that does not say whether it is an Abo or one-off.
    OrderModeMissing => "order_mode_missing",
    /// An ESA order that names no Bindungsfrist of the offer.
    BindingPeriodMissing => "binding_period_missing",
    /// `product` is not in the Codeliste der Konfigurationen Kapitel 4.6.
    ProductUnknown => "product_unknown",
    /// Whether the installed meters deliver the values of `product` is not on record.
    DeviceCapabilityUnknown => "device_capability_unknown",
    /// Whether this MSB offers `product` is not in its catalogue.
    ProductOfferUnrecorded => "product_offer_unrecorded",
    /// `product` is optional and offering it is the MSB's commercial decision.
    ProductOptional => "product_optional",
    /// Which MSB serves the location in the Leistungszeitraum is not on record.
    OperatorAssignmentUnknown => "operator_assignment_unknown",
    /// An Abbestellung without its end date.
    EndDateMissing => "end_date_missing",
    /// The start of the Abo being ended is unknown.
    SubscriptionStartUnknown => "subscription_start_unknown",
    /// An ESA Werteanfrage passes every check and waits for a priced offer.
    ValueOfferDue => "value_offer_due",
}

/// Why an entry needs a person.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, Serialize, JsonSchema, ToSchema)]
pub struct ApprovalReason {
    pub code: ApprovalReasonCode,
    /// The values the code's sentence names (`ebd`, `product`, `device`, …).
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// What the check found, in the service's own words: for „Details", never
    /// the headline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
}

impl From<ApprovalReasonCode> for ApprovalReason {
    fn from(code: ApprovalReasonCode) -> Self {
        Self {
            code,
            params: BTreeMap::new(),
            finding: None,
        }
    }
}

impl ApprovalReason {
    /// Name a value of the sentence.
    #[must_use]
    pub fn with(mut self, name: &str, value: impl Into<String>) -> Self {
        self.params.insert(name.to_owned(), value.into());
        self
    }

    /// Attach what the check found.
    #[must_use]
    pub fn finding(mut self, finding: impl Into<String>) -> Self {
        self.finding = Some(finding.into());
        self
    }

    /// The reason of an escalation `mako-pruefung` returned: the code its text
    /// opens with (`code: text`), else [`ApprovalReasonCode::CheckUndecided`]
    /// in the tree `ebd`. The text itself is the finding either way.
    #[must_use]
    pub fn of_check(text: &str, ebd: Option<&str>) -> Self {
        let coded = text.split_once(": ").and_then(|(code, rest)| {
            ApprovalReasonCode::ALL
                .iter()
                .find(|c| c.as_str() == code)
                .map(|c| (*c, rest))
        });
        match coded {
            Some((code, rest)) => Self::from(code).finding(rest),
            None => {
                let reason = Self::from(ApprovalReasonCode::CheckUndecided).finding(text);
                match ebd {
                    Some(ebd) => reason.with("ebd", ebd),
                    None => reason,
                }
            }
        }
    }
}

/// Whether the answer is already decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum FreigabeArt {
    /// The module decided the answer and froze it; approving dispatches exactly
    /// [`Freigabe::antwort`], and a code stated beside it is refused.
    Gehalten,
    /// No answer was decided: the person states it, from
    /// [`Freigabe::codes_freigeben`] or [`Freigabe::codes_ablehnen`].
    Eskaliert,
}

/// One code with the BDEW's own wording for it in its tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, ToSchema)]
pub struct CodeBedeutung {
    /// DE 9013 — the Antwortcode.
    pub code: String,
    /// The wording the Entscheidungsbaum prints beside it.
    pub bedeutung: String,
}

/// The codes an answer of one cluster may carry, and the tree they come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, ToSchema)]
pub struct CodeAuswahl {
    /// The Entscheidungsbaum (`E_0623`, …); state it as `antwort_tree`.
    pub ebd: String,
    /// Every code of that tree in the cluster, in the catalogue's order.
    pub codes: Vec<CodeBedeutung>,
}

/// The decided answer a held entry is approved with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, ToSchema)]
pub struct Antwort {
    /// DE 9013 — the frozen Antwortcode.
    pub code: String,
    /// The tree the code was resolved in, when one is known.
    pub ebd: Option<String>,
    /// The BDEW's wording for `code` in `ebd`; `None` when the tree does not
    /// publish it — never a guess from another tree.
    pub bedeutung: Option<String>,
}

/// The first market command in an approved pair still awaiting acknowledgement.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PendingDelivery {
    Confirmation,
    SupplierNotice,
}

/// The dated evidence for the GPKE Geschäftsvorfall 3 Information.
#[derive(Debug, Clone, serde::Deserialize, Serialize, JsonSchema, ToSchema)]
pub struct TrancheReview {
    /// SG4 IDE+24 on the originating Anmeldung.
    pub application_reference: Option<String>,
    /// Requested Zuordnungsbeginn (German civil date).
    #[schemars(extend("format" = "date"))]
    pub effective_date: String,
    /// Every confirmed appointment effective on that date.
    pub assignments: Vec<TrancheShare>,
}

/// One supplier's specific effective assignment on the generating MaLo.
#[derive(Debug, Clone, serde::Deserialize, Serialize, JsonSchema, ToSchema)]
pub struct TrancheShare {
    /// Incumbent supplier's market-partner ID.
    pub supplier_id: String,
    /// Named Tranche, when recorded by the NB.
    pub tranche_id: Option<String>,
    /// Exact percentage assigned on the requested date.
    #[schemars(extend("format" = "decimal"))]
    pub percentage: String,
}

/// One approval-queue entry, as a person deciding it sees it.
#[derive(Debug, Clone, Serialize, JsonSchema, ToSchema)]
pub struct Freigabe {
    /// The queue entry — what approve / reject address.
    pub id: String,
    /// The market process the decision answers.
    pub process_id: String,
    /// Business document awaiting this decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_document: Option<String>,
    /// BDEW Prüfidentifikator of the inbound message.
    pub pid: i32,
    /// The Marktlokation (the location for an ESA order), where there is one.
    pub malo_id: Option<String>,
    /// The Marktrolle the answer is dispatched under (`NB`, `LF`, `MSB`).
    pub marktrolle: Option<String>,
    /// Why the entry needs a person. The Frist it runs against is `expires_at`.
    pub grund: ApprovalReason,
    /// Original application and NB roster requiring manual market clarification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tranche_review: Option<TrancheReview>,
    /// Held answer or escalation.
    pub art: FreigabeArt,
    /// The frozen answer of a held entry.
    pub antwort: Option<Antwort>,
    /// The codes approving is stated with — an escalation's Zustimmungen.
    /// `None` when approving needs no code: a held entry goes as frozen.
    pub codes_freigeben: Option<CodeAuswahl>,
    /// The codes rejecting is stated with: the Ablehnungen, or — overriding a
    /// held Ablehnung — the Zustimmungen, because rejecting a held answer
    /// sends the other cluster. `None` when the refusal carries no code.
    pub codes_ablehnen: Option<CodeAuswahl>,
    /// The facts approving states beside the code, where the entry's own did
    /// not resolve — the Bilanzkreis, Versorgungsart, Abrechnungsintervall or
    /// Grundlage nach EnFG of an E/G Zustimmung. Empty when there are none to
    /// state.
    pub fakten_freigeben: Vec<Fakt>,
    /// The same for rejecting — a held E/G Ablehnung is overridden by the
    /// Bestätigung.
    pub fakten_ablehnen: Vec<Fakt>,
    /// The approval command accepts a separate operator note.
    #[serde(default)]
    pub bemerkung_freigeben: bool,
    /// The refusal command accepts a separate operator note.
    #[serde(default)]
    pub bemerkung_ablehnen: bool,
    /// Approving sends a market message.
    pub kann_freigeben: bool,
    /// Rejecting sends a market message.
    pub kann_ablehnen: bool,
    pub status: QueueStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_delivery: Option<PendingDelivery>,
    /// Latest market receipt of the linked incumbent notice, from the original Anmeldung.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub notice_deadline: Option<String>,
    /// Most recent failed attempt on the outstanding handoff.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub last_delivery_failure: Option<String>,
    /// Category of the failed handoff, safe to show alongside its timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_delivery_failure_reason: Option<crate::pg::approval::DeliveryFailure>,
    /// The business Antwortfrist less an hour of headroom, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub expires_at: String,
    /// RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub created_at: String,
    /// `sub` of the principal who decided.
    pub decided_by: Option<String>,
    /// RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub decided_at: Option<String>,
    /// The SHA-256 of the RFC 8785 canonical `{command, body}` the decision
    /// dispatched — the hash `rehearse_decision` states as `body_sha256`, so a
    /// proposal checked for that body went out unchanged exactly when they are
    /// equal. `None` while pending and for a decision with no message.
    pub gesendet_sha256: Option<String>,
}

/// A fact a decision states beside its code, under the body key `feld`.
#[derive(Debug, Clone, Serialize, JsonSchema, ToSchema, PartialEq, Eq)]
pub struct Fakt {
    /// The key of the field the decision body requires.
    pub feld: String,
    /// What it is, with the segment it rides.
    pub bezeichnung: String,
    /// Allowed choices, empty for an operator-supplied value.
    pub werte: Vec<FaktWert>,
    /// The Antwortcodes the fact is stated with; absent for a fact every
    /// answer states. Beside any other code it is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nur_codes: Vec<String>,
}

/// One admissible value of a [`Fakt`].
#[derive(Debug, Clone, Serialize, JsonSchema, ToSchema, PartialEq, Eq)]
pub struct FaktWert {
    /// What the decision sends — a code, or a number written as text.
    pub wert: String,
    pub bedeutung: String,
}

/// The wording of a contract fact an answer states beside its code.
#[must_use]
pub(crate) fn vertragsangabe(feld: &str) -> &'static str {
    match feld {
        "bestaetigtes_ende" => "bereits bestätigtes Vertragsende",
        "bestaetigt_gegenueber" => "wem das Vertragsende bestätigt wurde",
        "abweichender_termin" => "Termin, den die Antwort nennt",
        _ => "Kündigungsfrist des Vertrags",
    }
}

/// The facts `command` still needs over `frozen`, described for the view.
fn fakten(
    pid: i32,
    command: Option<&str>,
    frozen: Option<&serde_json::Value>,
    codes: Option<&CodeAuswahl>,
) -> Vec<Fakt> {
    let Some(command) = command else {
        return Vec::new();
    };
    let mut fakten = Vec::new();
    if crate::pg::approval::requires_assignment_data(pid, command)
        && !frozen.is_some_and(|body| body["stammdaten"].is_object())
    {
        fakten.push(Fakt {
            feld: "stammdaten".into(),
            bezeichnung: "Stammdaten der Messlokation".into(),
            werte: vec![],
            nur_codes: vec![],
        });
    }
    let liefervertrag = crate::pg::approval::ablehnung_kuendigung(command);
    let frozen_code = frozen.and_then(frozen_code);
    for feld in [
        "bestaetigtes_ende",
        "bestaetigt_gegenueber",
        "abweichender_termin",
        "kuendigungsfrist",
    ] {
        let mut bezeichnung = vertragsangabe(feld).to_owned();
        let mut werte = vec![];
        match feld {
            "bestaetigt_gegenueber" => {
                werte = [("kunde", "dem Kunden"), ("lieferant", "einem Lieferanten")]
                    .map(|(wert, bedeutung)| FaktWert {
                        wert: wert.to_owned(),
                        bedeutung: bedeutung.to_owned(),
                    })
                    .to_vec();
            }
            "kuendigungsfrist" if liefervertrag => bezeichnung.push_str(
                " (01MR: ein Monat, jederzeit · 03MQ: zum Quartalsende · 01MT: zum genannten Termin)",
            ),
            "kuendigungsfrist" => bezeichnung.push_str(
                " (03MR: drei Monate, jederzeit · 03MQ: zum Quartalsende · 03MT+0930: zum 30.09.)",
            ),
            _ => {}
        }
        // Beside a frozen code the fact belongs to the answer, unless frozen too.
        if let Some(code) = frozen_code {
            if crate::pg::approval::fakten_zum_code(pid, command, code).contains(&feld)
                && frozen.is_none_or(|body| body.get(feld).is_none())
            {
                fakten.push(Fakt {
                    feld: feld.into(),
                    bezeichnung,
                    werte,
                    nur_codes: vec![],
                });
            }
            continue;
        }
        let nur_codes: Vec<String> = codes
            .into_iter()
            .flat_map(|a| &a.codes)
            .filter(|c| crate::pg::approval::fakten_zum_code(pid, command, &c.code).contains(&feld))
            .map(|c| c.code.clone())
            .collect();
        if !nur_codes.is_empty() {
            fakten.push(Fakt {
                feld: feld.into(),
                bezeichnung,
                werte,
                nur_codes,
            });
        }
    }
    fakten.extend(fehlende_fakten(command, frozen).into_iter().map(|feld| {
        let wert = |wert: &str, bedeutung: &str| FaktWert {
            wert: wert.to_owned(),
            bedeutung: bedeutung.to_owned(),
        };
        let (bezeichnung, werte) = match feld {
            "nachricht" if command == mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN => {
                ("IFTSTA", Vec::new())
            }
            "nachricht" => ("QUOTES", Vec::new()),
            "versorgungsart" => (
                "Versorgungsart (SG10 CCI+Z36)",
                vec![
                    wert("ZD0", "Grundversorgung (§ 36 EnWG)"),
                    wert("ZC9", "Ersatzversorgung (§ 38 EnWG)"),
                    wert("ZE3", "vertragliche Ersatzbelieferung"),
                ],
            ),
            "abrechnungsintervall_monate" => (
                "Abrechnungsintervall des LF in Monaten (SG6 DTM+Z20)",
                mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE
                    .iter()
                    .map(|n| {
                        let text = if *n == 1 {
                            "1 Monat".to_owned()
                        } else {
                            format!("{n} Monate")
                        };
                        wert(&n.to_string(), &text)
                    })
                    .collect(),
            ),
            "enfg" => (
                "Grundlage zur Verringerung der Umlagen nach EnFG (SG8 SEQ+Z75 CCI+Z61; \
                     beside ZF9 the Grund der Privilegierung, SG10 CAV)",
                crate::pg::approval::enfg_werte()
                    .iter()
                    .map(|(w, b)| wert(w, b))
                    .collect(),
            ),
            crate::pg::approval::VORJAHRESVERBRAUCH => {
                ("Vorjahresverbrauch in kWh (SG9 QTY+Z09)", Vec::new())
            }
            "melo_id" => ("Messlokation", Vec::new()),
            _ => ("Bilanzkreis des LF", Vec::new()),
        };
        Fakt {
            feld: feld.to_owned(),
            bezeichnung: bezeichnung.to_owned(),
            werte,
            nur_codes: vec![],
        }
    }));
    fakten
}

/// One page of the queue, as `list_pending_approvals` and `GET /api/v1/queue`
/// answer it.
#[derive(Debug, Clone, Serialize, JsonSchema, ToSchema)]
pub struct Freigaben {
    /// The earliest `expires_at` first.
    pub freigaben: Vec<Freigabe>,
    /// How many entries the filter selects, on this page or not.
    pub gesamt: i64,
    /// Pass as `nach` for the next page; absent on the last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weiter: Option<String>,
}

/// Which entries of the queue to list.
#[derive(Debug, Default, serde::Deserialize, JsonSchema, utoipa::IntoParams)]
#[serde(deny_unknown_fields, default)]
#[into_params(parameter_in = Query)]
pub struct ListQueueParams {
    /// `Pending` (default), `Approved`, `Rejected` or `Expired`.
    pub status: Option<String>,
    /// Only the entries answered under this Marktrolle (`NB`, `LF`, `MSB`);
    /// every role's when absent.
    pub marktrolle: Option<String>,
    /// Only the entries of this process (its UUID) — every Freigabe a
    /// Prozess holds, however long the queue.
    pub process_id: Option<String>,
    /// Only the entries on this Marktlokation (the location for an ESA order).
    pub malo_id: Option<String>,
    /// Only the entries answering this Prüfidentifikator.
    pub pid: Option<i32>,
    /// At most this many entries (default 50, at most 200).
    pub limit: Option<u32>,
    /// The `weiter` of the previous page.
    pub nach: Option<String>,
}

/// Why a page of the queue was not listed.
#[derive(Debug, thiserror::Error)]
pub enum ListQueueError {
    /// The named parameter does not parse.
    #[error("{0} is not valid")]
    Invalid(&'static str),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The page `params` selects of `tenant`'s queue.
///
/// # Errors
///
/// [`ListQueueError::Invalid`] naming the parameter, or a database failure.
pub async fn list_queue(
    queue: &crate::pg::approval::PgApprovalQueue,
    tenant: &str,
    params: &ListQueueParams,
) -> Result<Freigaben, ListQueueError> {
    use crate::pg::approval::{QueueCursor, QueueFilter};
    fn stated(v: Option<&String>) -> Option<&str> {
        v.map(|s| s.trim()).filter(|s| !s.is_empty())
    }
    let filter = QueueFilter {
        status: Some(match stated(params.status.as_ref()) {
            Some(s) => s.parse().map_err(|_| ListQueueError::Invalid("status"))?,
            None => QueueStatus::Pending,
        }),
        marktrolle: stated(params.marktrolle.as_ref()).map(str::to_owned),
        process_id: stated(params.process_id.as_ref())
            .map(str::parse::<uuid::Uuid>)
            .transpose()
            .map_err(|_| ListQueueError::Invalid("process_id"))?,
        malo_id: stated(params.malo_id.as_ref()).map(str::to_owned),
        pid: params.pid,
    };
    let after = stated(params.nach.as_ref())
        .map(|c| QueueCursor::decode(c).ok_or(ListQueueError::Invalid("nach")))
        .transpose()?;
    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let page = queue.list_page(tenant, &filter, after, limit).await?;
    Ok(Freigaben {
        freigaben: page.entries.iter().map(Freigabe::from_entry).collect(),
        gesamt: page.gesamt,
        weiter: page.weiter.map(|c| c.encode()),
    })
}

fn rfc3339(t: time::OffsetDateTime) -> String {
    use time::format_description::well_known::Rfc3339;
    t.format(&Rfc3339).unwrap_or_default()
}

fn text<'a>(body: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The frozen Antwortcode of a body: `antwort_code`, or `antwortcode` on a WiM
/// MSB-Wechsel answer (the key `makod`'s `dispatch_wim_antwort` reads first).
fn frozen_code(body: &serde_json::Value) -> Option<&str> {
    text(body, "antwort_code").or_else(|| text(body, "antwortcode"))
}

/// Every code of `ebd` in `cluster`, or `None` when the tree publishes none.
fn auswahl(ebd: &str, cluster: Cluster) -> Option<CodeAuswahl> {
    let codes: Vec<CodeBedeutung> = codes::codes_im_cluster(ebd, cluster)
        .map(|c| CodeBedeutung {
            code: c.code.to_owned(),
            bedeutung: c.bedeutung.to_owned(),
        })
        .collect();
    (!codes.is_empty()).then(|| CodeAuswahl {
        ebd: ebd.to_owned(),
        codes,
    })
}

/// `auswahl` without the codes no answer to `pid` can be given under.
fn sendbar(pid: i32, mut auswahl: CodeAuswahl) -> CodeAuswahl {
    let pid = u32::try_from(pid).unwrap_or_default();
    auswahl
        .codes
        .retain(|c| mako_wim::geraetewechsel::antwort_code_zulaessig(pid, &c.code));
    auswahl
}

/// The tree an operator's Bestätigung draws from, given the tree the module
/// decided in: a Vorprüfung (`E_0622` / `E_3005`) publishes Ablehnungen only
/// and hands a surviving message to its Zustimmungs-tree.
#[must_use]
pub fn zustimmungsbaum(ebd: &str) -> &str {
    codes::zustimmung_tree_of(ebd).unwrap_or(ebd)
}

/// The tree and cluster the code of a decision must come from — `approve` or
/// reject — or `None` where that decision states no code. The one rule the
/// view offers codes by and [`crate::pg::approval::check_operator_code`]
/// refuses by, so the Desk can never offer a code processd would refuse.
#[must_use]
pub fn erwarteter_code(entry: &ApprovalQueueEntry, approve: bool) -> Option<(&str, Cluster)> {
    let ebd = entry.ablehnung_ebd.as_deref()?;
    let zustimmung = match (Freigabe::held_answer(entry), approve) {
        (None, approve) => approve,
        // Frozen: approving sends exactly the held answer.
        (Some(_), true) => return None,
        // Overriding a held answer states the other cluster.
        (Some(antwort), false) => !antwort
            .ebd
            .as_deref()
            .and_then(|t| codes::lookup(t, &antwort.code))
            .and_then(mako_pruefung::AntwortCode::ist_zustimmung)?,
    };
    Some(if zustimmung {
        (zustimmungsbaum(ebd), Cluster::Zustimmung)
    } else {
        (ebd, Cluster::Ablehnung)
    })
}

impl Freigabe {
    /// Whether `entry` holds a decided answer.
    ///
    /// A frozen address alone cannot establish a decision. A held answer
    /// must include its Antwortcode or reason when the command takes one.
    #[must_use]
    pub fn art_von(entry: &ApprovalQueueEntry) -> FreigabeArt {
        match &entry.answer_payload {
            Some(body) if frozen_code(body).is_some() || text(body, "reason").is_some() => {
                FreigabeArt::Gehalten
            }
            _ => FreigabeArt::Eskaliert,
        }
    }

    /// The frozen answer of a held entry, read inside its tree.
    fn held_answer(entry: &ApprovalQueueEntry) -> Option<Antwort> {
        let body = entry.answer_payload.as_ref()?;
        let code = frozen_code(body)?;
        // The tree the frozen body names, else the one the module decided
        // in — the answer was drawn from it (the LF and ESA bodies name the
        // wire Codeliste or nothing, the MSB body nothing at all).
        let tree = text(body, "antwort_tree").or(entry.ablehnung_ebd.as_deref());
        Some(Antwort {
            code: code.to_owned(),
            ebd: tree.map(ToOwned::to_owned),
            bedeutung: tree
                .and_then(|t| codes::lookup(t, code))
                .map(|c| c.bedeutung.to_owned()),
        })
    }

    /// The decision view of `entry`.
    #[must_use]
    pub fn from_entry(entry: &ApprovalQueueEntry) -> Self {
        let art = Self::art_von(entry);
        let antwort = Self::held_answer(entry);
        let approve_command = entry.decision_command(true).ok().flatten();
        let codes_freigeben = approve_command
            .and_then(|_| erwarteter_code(entry, true))
            .and_then(|(tree, cluster)| auswahl(tree, cluster))
            .map(|a| sendbar(entry.pid, a));
        let codes_ablehnen = entry
            .reject_command
            .as_ref()
            .and_then(|_| erwarteter_code(entry, false))
            .and_then(|(tree, cluster)| auswahl(tree, cluster));
        Self {
            id: entry.id.to_string(),
            process_id: entry.process_id.to_string(),
            pid: entry.pid,
            request_document: entry.request_document.clone(),
            malo_id: entry.malo_id.clone(),
            marktrolle: entry.marktrolle.clone(),
            grund: entry.grund.clone(),
            tranche_review: entry.tranche_review.clone(),
            art,
            antwort,
            fakten_freigeben: fakten(
                entry.pid,
                approve_command,
                entry.answer_payload.as_ref(),
                codes_freigeben.as_ref(),
            ),
            fakten_ablehnen: fakten(
                entry.pid,
                entry.reject_command.as_deref(),
                entry.reject_payload.as_ref(),
                codes_ablehnen.as_ref(),
            ),
            codes_freigeben,
            codes_ablehnen,
            bemerkung_freigeben: approve_command.is_some_and(crate::pg::approval::accepts_note),
            bemerkung_ablehnen: entry
                .reject_command
                .as_deref()
                .is_some_and(crate::pg::approval::accepts_note),
            kann_freigeben: approve_command.is_some(),
            kann_ablehnen: entry.reject_command.is_some(),
            pending_delivery: entry.dispatch_due_at.map(|_| {
                if entry.confirmation_accepted_at.is_none() {
                    PendingDelivery::Confirmation
                } else {
                    PendingDelivery::SupplierNotice
                }
            }),
            notice_deadline: entry.followup_deadline.map(rfc3339),
            last_delivery_failure: entry.last_dispatch_failure.map(rfc3339),
            last_delivery_failure_reason: entry.last_dispatch_failure_reason,
            status: entry.status,
            expires_at: rfc3339(entry.expires_at),
            created_at: rfc3339(entry.created_at),
            decided_by: entry.decided_by.clone(),
            decided_at: entry.decided_at.map(rfc3339),
            gesendet_sha256: entry.gesendet_sha256.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_pruefung::codes::{EBD_ANMELDUNG_DIREKT_ABLEHNBAR, EBD_LIEFERBEGINN};
    use uuid::Uuid;

    fn entry() -> ApprovalQueueEntry {
        ApprovalQueueEntry::pending(
            Uuid::nil(),
            55_001,
            Some("51238696012".into()),
            ApprovalReasonCode::AcceptHeld.into(),
            time::macros::datetime!(2026-07-09 09:00 UTC),
            "t".into(),
            "test-regel",
        )
        .with_commands(
            mako_markt::commands::GPKE_LIEFERBEGINN_BESTAETIGEN,
            mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN,
            Some("NB"),
        )
    }

    /// The Desk's catalogues hold a sentence for every code a service can queue
    /// with, in both languages: a code without one leaves the operator a
    /// Freigabe that does not say why it waits.
    #[test]
    fn every_reason_code_has_a_sentence_in_both_desk_languages() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../desk/src/i18n/freigabegruende.ts"
        );
        let catalogue = std::fs::read_to_string(path).expect("the Desk's approval reasons");
        for code in ApprovalReasonCode::ALL {
            let key = format!("    {}: ", code.as_str());
            let multiline = format!("    {}:\n", code.as_str());
            assert_eq!(
                catalogue.matches(&key).count() + catalogue.matches(&multiline).count(),
                2,
                "{} needs one German and one English sentence in {path}",
                code.as_str()
            );
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::json!(code.as_str())
            );
        }
    }

    /// An escalation of the check carries its code when its text opens with a
    /// known one, and names its Entscheidungsbaum when it does not; the text is
    /// the finding, never the headline.
    #[test]
    fn a_check_escalation_becomes_a_code_with_its_text_as_finding() {
        let coded = ApprovalReason::of_check(
            "tranche_competing_registration: another Anmeldung is open",
            Some("E_0623"),
        );
        assert_eq!(coded.code, ApprovalReasonCode::TrancheCompetingRegistration);
        assert_eq!(coded.finding.as_deref(), Some("another Anmeldung is open"));

        let free = ApprovalReason::of_check("MaLo 1: no supply record", Some("E_0622"));
        assert_eq!(free.code, ApprovalReasonCode::CheckUndecided);
        assert_eq!(free.params["ebd"], "E_0622");
        assert_eq!(free.finding.as_deref(), Some("MaLo 1: no supply record"));
    }

    /// A held Accept shows the code it was frozen with and the BDEW's wording
    /// for it in its own tree, and offers no Zustimmungscodes.
    #[test]
    fn a_held_entry_is_gehalten_with_its_frozen_code_and_wording() {
        let e = entry()
            .with_ebd(EBD_LIEFERBEGINN)
            .with_answer_payload(serde_json::json!({
                "antwort_code": "A51", "antwort_tree": EBD_LIEFERBEGINN, "zustimmung": true,
            }));
        let f = Freigabe::from_entry(&e);
        assert_eq!(f.art, FreigabeArt::Gehalten);
        let antwort = f.antwort.expect("a held entry shows its answer");
        assert_eq!(antwort.code, "A51");
        assert_eq!(antwort.ebd.as_deref(), Some(EBD_LIEFERBEGINN));
        assert_eq!(
            antwort.bedeutung.as_deref(),
            Some(
                codes::lookup(EBD_LIEFERBEGINN, "A51")
                    .expect("E_0623 publishes A51")
                    .bedeutung
            )
        );
        assert!(f.codes_freigeben.is_none(), "approved as frozen");
        assert_eq!(f.marktrolle.as_deref(), Some("NB"));
        assert_eq!(f.expires_at, "2026-07-09T09:00:00Z");
    }

    /// An escalation carries no answer; the person picks one from the tree's
    /// two clusters — Ablehnungen from the Vorprüfung it stopped in, the
    /// Zustimmung from the tree the Vorprüfung hands over to.
    #[test]
    fn an_escalated_entry_is_eskaliert_with_no_antwort() {
        let f = Freigabe::from_entry(&entry().with_ebd(EBD_ANMELDUNG_DIREKT_ABLEHNBAR));
        assert_eq!(f.art, FreigabeArt::Eskaliert);
        assert!(f.antwort.is_none());
        assert!(f.kann_freigeben && f.kann_ablehnen);
        let zustimmung = f
            .codes_freigeben
            .expect("an escalation is approved with a code");
        assert_eq!(zustimmung.ebd, EBD_LIEFERBEGINN);
        assert!(zustimmung.codes.iter().all(|c| {
            codes::lookup(EBD_LIEFERBEGINN, &c.code)
                .is_some_and(|a| a.cluster == Cluster::Zustimmung)
        }));
    }

    /// `ablehnung.codes` are exactly the tree's Ablehnungs-Cluster, with the
    /// tree's own wording.
    #[test]
    fn ablehnung_codes_are_exactly_the_trees_ablehnung_codes() {
        let f = Freigabe::from_entry(&entry().with_ebd(EBD_ANMELDUNG_DIREKT_ABLEHNBAR));
        let ablehnung = f.codes_ablehnen.expect("E_0622 publishes Ablehnungen");
        assert_eq!(ablehnung.ebd, EBD_ANMELDUNG_DIREKT_ABLEHNBAR);
        let want: Vec<(String, String)> = codes::E_0622_CODES
            .iter()
            .filter(|c| c.cluster == Cluster::Ablehnung)
            .map(|c| (c.code.to_owned(), c.bedeutung.to_owned()))
            .collect();
        let got: Vec<(String, String)> = ablehnung
            .codes
            .into_iter()
            .map(|c| (c.code, c.bedeutung))
            .collect();
        assert_eq!(got, want);
    }

    /// A body that only addresses the answer is not a held answer.
    #[test]
    fn an_address_only_body_is_an_escalation() {
        let msb = ApprovalQueueEntry::pending(
            Uuid::nil(),
            55_042,
            None,
            ApprovalReasonCode::AcceptHeld.into(),
            time::OffsetDateTime::UNIX_EPOCH,
            "t".into(),
            "test-regel",
        )
        .with_commands(
            mako_markt::commands::WIM_GERAETEWECHSEL_BESTAETIGEN,
            mako_markt::commands::WIM_GERAETEWECHSEL_ABLEHNEN,
            Some("NB"),
        )
        .with_answer_payload(serde_json::json!({ "melo_id": "DE0001234567890123456789012345678" }));
        assert_eq!(Freigabe::art_von(&msb), FreigabeArt::Eskaliert);
        let held = msb.with_answer_payload(serde_json::json!({
            "melo_id": "DE0001234567890123456789012345678", "antwortcode": "E15",
        }));
        assert_eq!(Freigabe::art_von(&held), FreigabeArt::Gehalten);
        // No tree recorded, no codes offered — never a guess.
        let f = Freigabe::from_entry(&held);
        assert!(f.codes_ablehnen.is_none());
        assert_eq!(f.antwort.and_then(|a| a.ebd), None);
    }

    /// Rejecting a held answer sends the other cluster, so the codes offered
    /// for „Ablehnen" are the Zustimmungen when the held answer is a refusal
    /// — the same rule processd checks the stated code against.
    #[test]
    fn overriding_a_held_ablehnung_offers_the_zustimmungen() {
        let held_ablehnung = codes::codes_im_cluster(EBD_LIEFERBEGINN, Cluster::Ablehnung)
            .next()
            .expect("E_0623 publishes Ablehnungen")
            .code;
        let e = entry()
            .with_ebd(EBD_LIEFERBEGINN)
            .with_answer_payload(serde_json::json!({
                "antwort_code": held_ablehnung, "antwort_tree": EBD_LIEFERBEGINN,
            }));
        let f = Freigabe::from_entry(&e);
        assert!(f.codes_freigeben.is_none(), "approved as frozen");
        let ablehnen = f.codes_ablehnen.expect("the override states a code");
        let zustimmungen: Vec<&str> =
            codes::codes_im_cluster(zustimmungsbaum(EBD_LIEFERBEGINN), Cluster::Zustimmung)
                .map(|c| c.code)
                .collect();
        assert_eq!(
            ablehnen
                .codes
                .iter()
                .map(|c| c.code.as_str())
                .collect::<Vec<_>>(),
            zustimmungen
        );
        // And processd accepts exactly what the view offers.
        let first = ablehnen.codes[0].code.clone();
        let operator = crate::pg::approval::OperatorAnswer {
            antwort_code: Some(first),
            antwort_tree: Some(ablehnen.ebd.clone()),
            antwort_codeliste: None,
            bemerkung: None,
            ..crate::pg::approval::OperatorAnswer::default()
        };
        assert!(crate::pg::approval::check_operator_code(&e, false, &operator).is_ok());
    }

    /// The view asks for exactly the facts `decision_body` refuses without: a
    /// Gas E/G entry whose Abrechnungsintervall froze lists the Bilanzkreis
    /// only, as free text; a bare Strom one lists its three facts, the
    /// Versorgungsart with the three codes `CCI+Z36` admits and the Grundlage
    /// nach EnFG with each Grund der Privilegierung beside `ZF9`.
    #[test]
    fn the_view_lists_the_facts_a_release_still_needs() {
        use mako_markt::commands as c;
        let gas = ApprovalQueueEntry::pending(
            Uuid::nil(),
            44_013,
            Some("51238696012".into()),
            ApprovalReasonCode::AcceptHeld.into(),
            time::macros::datetime!(2026-07-09 09:00 UTC),
            "t".into(),
            "test-regel",
        )
        .with_commands(c::GELI_EOG_BESTAETIGEN, c::GELI_EOG_ABLEHNEN, Some("LF"))
        .with_answer_payload(serde_json::json!({ "abrechnungsintervall_monate": 12 }));
        let f = Freigabe::from_entry(&gas);
        assert_eq!(f.art, FreigabeArt::Eskaliert, "frozen facts are no answer");
        let felder: Vec<&str> = f.fakten_freigeben.iter().map(|x| x.feld.as_str()).collect();
        assert_eq!(felder, ["bilanzkreis"]);
        assert!(f.fakten_freigeben[0].werte.is_empty());
        assert!(f.fakten_ablehnen.is_empty(), "a 44015 states no facts");

        let strom = ApprovalQueueEntry::pending(
            Uuid::nil(),
            55_013,
            Some("51238696012".into()),
            ApprovalReasonCode::AcceptHeld.into(),
            time::macros::datetime!(2026-07-09 09:00 UTC),
            "t".into(),
            "test-regel",
        )
        .with_commands(c::GPKE_EOG_BESTAETIGEN, c::GPKE_EOG_ABLEHNEN, Some("LF"));
        let f = Freigabe::from_entry(&strom);
        let felder: Vec<&str> = f.fakten_freigeben.iter().map(|x| x.feld.as_str()).collect();
        assert_eq!(felder, ["versorgungsart", "bilanzkreis", "enfg"]);
        // The Grundlage nach EnFG: ZG0, ZG1, and ZF9 once per Grund.
        let enfg: Vec<&str> = f.fakten_freigeben[2]
            .werte
            .iter()
            .map(|w| w.wert.as_str())
            .collect();
        assert_eq!(enfg.len(), 11, "{enfg:?}");
        assert!(enfg.contains(&"ZG0") && enfg.contains(&"ZF9+ZU6") && !enfg.contains(&"ZF9"));
        let codes: Vec<&str> = f.fakten_freigeben[0]
            .werte
            .iter()
            .map(|w| w.wert.as_str())
            .collect();
        for code in &codes {
            assert!(
                mako_gpke::Versorgungsart::from_code(code).is_some(),
                "{code}"
            );
        }
        assert_eq!(codes.len(), 3);
    }
}
