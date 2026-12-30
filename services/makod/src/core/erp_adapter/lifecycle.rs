//! Producer contracts for the distinct market outcomes carried by the two lifecycle types.

use mako_markt::{bo4e::Bo4e, market_patch::MarketPatch};
use mako_service::market_reference::MarketReference;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FixedSupplyTerm {
    end: String,
    reason: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DisplacedSupplier {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    original_application: Option<uuid::Uuid>,
    pub(crate) supplier: String,
    location: String,
    tranche: bool,
    #[schemars(extend("format" = "date"))]
    start: String,
}

impl DisplacedSupplier {
    pub(crate) fn from_gas_notice(event: &mako_engine::envelope::EventEnvelope) -> Option<Self> {
        let mako_geli_gas::GasSupplierChangeEvent::MeldungGesendet {
            pid: 44_038,
            payload,
            original_application,
        } = event.decode().ok()?
        else {
            return None;
        };
        Some(Self {
            supplier: payload["receiver"].as_str()?.into(),
            location: payload["malo"].as_str()?.into(),
            start: payload["process_date"].as_str()?.into(),
            tranche: false,
            original_application: original_application.map(mako_engine::ids::ProcessId::as_uuid),
        })
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfirmedTranche {
    parent: String,
    id: String,
    basis: String,
    percentage: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadingInterval {
    dtm_from: String,
    dtm_to: String,
    quantity_kwh: String,
    quality: String,
    obis_code: Option<String>,
    melo_id: Option<String>,
    herkunft: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MeterIndex {
    at: String,
    value: String,
    quality: String,
    obis_code: Option<String>,
    melo_id: Option<String>,
    herkunft: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AddressedMalo {
    pid: u32,
    sparte: String,
    own_role: String,
    own_mp_id: String,
    partner_mp_id: String,
    answer_context: String,
    market_reference: MarketReference,
    malo_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
    /// When an `executed` Sperrung or Entsperrung was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_at: Option<String>,
    /// The MSB an executed Sperrung or Entsperrung was reported to beside the
    /// LF. Absent on an `executed` outcome, no MSB was told.
    #[serde(skip_serializing_if = "Option::is_none")]
    msb_mp_id: Option<String>,
}

/// The LF's Sperr- or Entsperrauftrag at the NB, with what it asks of the
/// field work (ORDERS AHB 1.1b Kap. 4.3).
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct IncomingSupplyOrder {
    pid: u32,
    sparte: String,
    own_role: String,
    own_mp_id: String,
    partner_mp_id: String,
    answer_context: String,
    market_reference: MarketReference,
    malo_id: String,
    /// `DTM+137`, when the LF issued the order: nothing done for it lies
    /// before this instant.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    document_date: Option<String>,
    /// `DTM+203`, the fixed Sperrtermin.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    ausfuehrung_am: Option<String>,
    /// `DTM+469`, the earliest Sperrtermin.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    fruehestens_am: Option<String>,
    /// `IMD` `Z53` / `Z54`, the hours an Entsperrung may be carried out in.
    #[serde(skip_serializing_if = "Option::is_none")]
    arbeitszeit: Option<PermittedHours>,
    /// `NAD+Z24`, where the NB meets the LF's Beauftragter.
    #[serde(skip_serializing_if = "Option::is_none")]
    treffpunkt: Option<MeetingPoint>,
    /// `FTX+ACB`, the LF's remark.
    #[serde(skip_serializing_if = "Option::is_none")]
    hinweis: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum PermittedHours {
    WorkingHours,
    IncludingOutsideWorkingHours,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MeetingPoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    hinweis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strasse: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plz: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    land: Option<String>,
}

/// The MSB's Auftrag Änderung der Technik (ORDERS 17011): what is to be done
/// at which Messlokation in which period, and what came of it.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MeteringWork {
    pid: u32,
    sparte: String,
    own_role: String,
    own_mp_id: String,
    /// The NB or LF that ordered.
    partner_mp_id: String,
    answer_context: String,
    /// The Auftrag's `BGM` DE 1004.
    document_number: String,
    /// From the answer on: the 17011 does not say in which Marktrolle its
    /// sender ordered, the MSB states it when it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    market_reference: Option<MarketReference>,
    melo_id: Option<String>,
    /// `SG29 PIA+5` — the ordered Produkt-Codes.
    produkte: Vec<String>,
    /// First day of the ordered period.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date"))]
    fruehestens_am: Option<String>,
    /// Last day of the ordered period.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date"))]
    spaetestens_am: Option<String>,
    /// `rejected`, `executed` or `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    /// The day of the visit the outcome rests on.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date"))]
    besuch_am: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

/// `E_0233` decision received by the gMSB while the LF/NB notices remain due.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AnnouncementAnswered {
    pid: u32,
    melo_id: String,
    empfaengerrolle: String,
    own_role: String,
    partner_mp_id: String,
    answer_context: String,
    sparte: String,
    antwortcode: String,
    codeliste: String,
}

/// An answer given or received while the process still has work to do.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum ProcessAnswered {
    Announcement(Box<AnnouncementAnswered>),
    /// The NB confirmed the LF's order; the act and its report are due.
    SupplyOrder(Box<AddressedMalo>),
    /// The MSB confirmed a 17011; the visit is due.
    MeteringWork(Box<MeteringWork>),
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Announcement {
    pid: u32,
    melo_id: String,
    sparte: String,
    own_role: String,
    partner_mp_id: String,
    empfaengerrolle: String,
    answer_context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    own_mp_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender_mp_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    market_reference: Option<MarketReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct IncomingDeviceOrder {
    pid: u32,
    melo_id: String,
    vorgangsnummer: String,
    market_reference: MarketReference,
    process_date: Option<String>,
    own_mp_id: String,
    own_role: String,
    partner_mp_id: String,
    answer_context: String,
    sparte: String,
    /// `SG4 STS+7` DE 9013.
    transaktionsgrund: Option<String>,
    /// The Kündigung asks for the next possible date (`DTM+471`), which
    /// `process_date` then carries.
    naechstmoeglicher_termin: bool,
    /// An Anmeldung states the MSBN's Beauftragung (`SG4 AGR+9:Z04`).
    beauftragung: bool,
    /// The meter the order names. A Gas Kündigung or Anmeldung may name it in
    /// place of the Messlokation; `melo_id` is then empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    geraetenummer: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MaloOnly {
    pid: u32,
    malo_id: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AllocationNotice {
    pid: u32,
    malo_id: String,
    grid_operator: String,
    transaktionsgrund: Option<String>,
    process_date: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_supplier: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct IncomingSupplyApplication {
    pid: u32,
    malo_id: String,
    new_supplier: String,
    grid_operator: String,
    process_date: String,
    fixed_term: Option<FixedSupplyTerm>,
    bilanzierungsgebiet: Option<String>,
    bilanzkreis: Option<String>,
    bilanzierungsmethode: Option<String>,
    fallgruppe: Option<String>,
    transaktionsgrund: Option<String>,
    transaktionsgrund_ergaenzung: Option<String>,
    veraeusserungsform: Option<String>,
    tranchengroesse_prozent: Option<String>,
    vorgangsnummer: Option<String>,
    kunde_name: Option<String>,
    kunde_namensformat: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SupplierProcedure {
    pid: u32,
    malo_id: String,
    sender: String,
    receiver: String,
    grid_operator: String,
    process_date: String,
    termin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    transaktionsgrund: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transaktionsgrund_ergaenzung: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vorgangsnummer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uet_lieferanmeldung: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    naechstmoeglicher_termin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bilanzierungsbeginn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kunde_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kunde_namensformat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lfn_mp_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geraeteausbaudatum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fixed_term: Option<FixedSupplyTerm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_supplier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bilanzierungsmethode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallgruppe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gasqualitaet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    haushaltskunde: Option<bool>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadingOrder {
    pid: u32,
    request_document: String,
    malo_id: String,
    lokations_id: String,
    esa_mp_id: String,
    msb_mp_id: String,
    ebene: String,
    messprodukt: String,
    abonnement: String,
    ausfuehrungsdatum: String,
    bindungsfrist: Option<String>,
    lieferung_begonnen: bool,
    abo_beginn: Option<String>,
    bereits_beendet_zum: Option<String>,
    juengste_lieferung: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct IncomingInvoice {
    pid: u32,
    invoice_ref: String,
    sender_mp_id: String,
    receiver_gln: String,
    workflow: String,
    #[schemars(with = "Option<Bo4e<rubo4e::current::Rechnung>>")]
    rechnung: Option<Box<rubo4e::current::Rechnung>>,
    bestellung_ref: Option<String>,
    rechnungstyp: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PaymentRefusal {
    pid: u32,
    invoice_ref: Option<String>,
    sender_mp_id: Option<String>,
    workflow: String,
    comdis_ref: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct InvoiceOutcome {
    pid: u32,
    invoice_ref: String,
    workflow: String,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadingDelivery {
    pid: u32,
    malo_id: String,
    sender: String,
    message_ref: String,
    sparte: String,
    mscons_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bestellung_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    brennwert_kwh_per_m3: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zustandszahl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gasqualitaet: Option<String>,
    reads: Vec<ReadingInterval>,
    zaehlerstaende: Vec<MeterIndex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MasterDataOutcome {
    pid: u32,
    malo_id: String,
    objekt: String,
    /// The Verantwortlicher who sent the Änderung (UNB DE0004).
    sender: String,
    aenderungsdatum: String,
    stammdaten_patch: Option<MarketPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    paket: Option<mako_markt::repository::PaketChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SupplierOutcome {
    pid: u32,
    malo_id: String,
    process_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grid_operator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_supplier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_supplier: Option<String>,
    accepted: bool,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ohne_antwort: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lfa_lieferende: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    displaced_assignments: Option<Vec<DisplacedSupplier>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmed_tranche: Option<ConfirmedTranche>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct EogOutcome {
    pid: u32,
    malo_id: String,
    new_supplier: String,
    grid_operator: String,
    process_date: String,
    eog_art: String,
    transaktionsgrund: Option<String>,
    haushaltskunde: Option<bool>,
    bilanzkreis: Option<String>,
    ohne_antwort: bool,
    kunde_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BalancingAuthorization {
    pid: u32,
    serie: String,
    vorgang: String,
    bkv_mp_id: String,
    lf_mp_id: String,
    bilanzkreis: String,
    bilanzierungsgebiet: String,
    zeitreihentyp: String,
    datum: String,
    nachrichtendatum: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MeterOperatorAssigned {
    pid: u32,
    melo_id: String,
    msb_mp_id: String,
    zuordnungsbeginn: Option<String>,
    zuordnung_stunde: u8,
    sparte: String,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MeterOrderRefused {
    pid: u32,
    bestellbezug: String,
    msbn_mp_id: String,
    accepted: bool,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    antwortcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codeliste: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CommercialPriceRequest {
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    requester_role: Option<String>,
    request_document: String,
    location_id: String,
    own_mp_id: String,
    partner_mp_id: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum ProcessInitiated {
    CommercialPriceRequest(Box<CommercialPriceRequest>),
    MaloOnly(Box<MaloOnly>),
    SupplierProcedure(Box<SupplierProcedure>),
    IncomingSupplyApplication(Box<IncomingSupplyApplication>),
    AllocationNotice(Box<AllocationNotice>),
    AddressedMalo(Box<AddressedMalo>),
    IncomingSupplyOrder(Box<IncomingSupplyOrder>),
    Announcement(Box<Announcement>),
    IncomingDeviceOrder(Box<IncomingDeviceOrder>),
    MeteringWork(Box<MeteringWork>),
    ReadingOrder(Box<ReadingOrder>),
    IncomingInvoice(Box<IncomingInvoice>),
    PaymentRefusal(Box<PaymentRefusal>),
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum ProcessCompleted {
    SupplierOutcome(Box<SupplierOutcome>),
    EogOutcome(Box<EogOutcome>),
    AddressedMalo(Box<AddressedMalo>),
    Announcement(Box<Announcement>),
    MasterDataOutcome(Box<MasterDataOutcome>),
    ReadingDelivery(Box<ReadingDelivery>),
    BalancingAuthorization(Box<BalancingAuthorization>),
    MeterOperatorAssigned(Box<MeterOperatorAssigned>),
    MeterOrderRefused(Box<MeterOrderRefused>),
    MeteringWork(Box<MeteringWork>),
    InvoiceOutcome(Box<InvoiceOutcome>),
}
