//! CloudEvent dispatch and inbound routing for `vertragd`.
//!
//! # Emitted
//!
//! The subscription worker signs each delivery.
//!
//! | Event type | When |
//! |---|---|
//! | `de.mako.contract.suspension-order.changed` | Creditor suspension and resume item outcomes |
//! | `de.mako.contract.party-erased` | A party’s erasure commits, identified by its customer UUID |
//! | `de.mako.vertrag.erstellt` | A contract is created outside a Bestellung |
//! | `de.mako.vertrag.aktiv` | All components NB-confirmed, billing may start |
//! | `de.mako.vertrag.lieferbeginn.bestaetigt` | The grid operator confirmed one component's Anmeldung; with the Lieferbeginn and the caller's references |
//! | `de.mako.vertrag.lieferbeginn.abgelehnt` | The grid operator refused one component's Anmeldung; with the Antwortcode and its Codeliste |
//! | `de.mako.vertrag.lieferbeginn.storniert` | One component's Lieferbeginn is storniert — confirmed by the receiver (55023/44023) or made on the contract; `anlass` says which. A contract left `STORNIERT` also announces its product `cancelled` |
//! | `de.mako.vertrag.stornierung.marktprozess` | The contract ended a component while its Anmeldung or its Kündigung beim Vorversorger (`vorgang`) was with the market — one event per process; `stand` is `offen` (to be storniert in `processd`), `bestaetigt` (the receiver confirmed it) or `beendet` |
//! | `de.mako.vertrag.ersatzversorgung.begonnen` | An Ersatzversorgung contract was written — from the NB's 55013 or the contract route |
//! | `de.mako.vertrag.zuordnung.beendet` | The NB ended this supplier's Zuordnung (55037/44037); the component's Lieferende is the Zuordnungsende |
//! | `de.mako.vertrag.kuendigung-neulieferant.eingegangen` | A new supplier's Kündigung reached this deployment as the old supplier (55016/44016) |
//! | `de.mako.vertrag.kuendigung-vorversorger.bestaetigt` | The previous supplier confirmed the Kündigung sent on the customer's behalf |
//! | `de.mako.vertrag.kuendigung-vorversorger.abgelehnt` | It refused, with the Antwortcode's class and whether the Anmeldung went out |
//! | `de.mako.vertrag.kuendigung-vorversorger.storniert` | It confirmed the Stornierung of the Kündigung; the Anmeldung waits for a person |
//! | `de.mako.vertrag.gekuendigt` | Contract termination recorded, including each child in a Rahmenvertrag cascade |
//! | `de.mako.vertrag.kuendigung` | Kündigung accepted, Lieferende dispatched |
//! | `de.mako.vertrag.kuendigung-widerrufen` | Kündigung withdrawn before Lieferende |
//! | `de.mako.vertrag.tarifwechsel` | Product change applied immediately |
//! | `de.mako.vertrag.tarifwechsel-geplant` | Future-dated product change stored |
//! | `de.mako.vertrag.preisgarantie-hinterlegt` | Price guarantee stored/replaced |
//! | `de.mako.vertrag.preisaenderung.ankuendigung` | The notice worker issues a pending supplier price change before Wirksamkeit |
//! | `de.mako.vertrag.autoerneuerung.ankuendigung` | 30 days before auto-renewal |
//! | `de.mako.vertrag.ablauf.ankuendigung` | 30 days before vertragsende / preisgarantie_bis |
//! | `de.mako.vertrag.belieferung.beendet` | The last actual Lieferende has passed and no supply is pending |
//! | `de.mako.vertrag.bestellung.eingegangen` | An online order and its Bestellnachweis are stored (`subject` = `bestellreferenz`) |
//! | `de.mako.vertrag.bestellung.angenommen` | The order became a contract — at the click (`mit_bestellung`) or at acceptance (`mit_annahme`) |
//! | `de.mako.vertrag.bestellung.abgelehnt` | The operator refused the order (`mit_annahme`) |
//! | `de.mako.vertrag.widerruf.eingegangen` | A consumer's Widerruf was recorded, with `rechtzeitig`, `wirkung` and `wertersatz_geschuldet` |
//!
//! A Kündigung schedules the end of supply. The expiry worker confirms the last actual Lieferende.

mod lifecycle;
mod order;
mod withdrawal;
pub use lifecycle::*;
pub use order::{CheckoutFact, checkout_event};
pub(crate) use order::{
    MarketConfirmation, MarketRefusal, MarketWithdrawal, accepted_events, market_order_event,
};
pub(crate) use withdrawal::withdrawal_events;

use serde_json::Value;
use uuid::Uuid;

/// Build a `de.mako.vertrag.bestellung.*` / `de.mako.vertrag.widerruf.*` CloudEvent.
///
/// `subject` is the partner's own `bestellreferenz` — the reference the front
/// end that posted the order knows it by — and `correlationid` the
/// Bestellung, so every event of one order correlates without parsing `data`.
///
/// # Errors
///
/// Returns the serialization error if the payload cannot be encoded.
#[must_use = "the order event is part of the transaction"]
pub fn typed_bestell_event<P: mako_service::EventPayload>(
    bestellreferenz: &str,
    bestellung_id: Uuid,
    tenant: &str,
    payload: &P,
) -> Result<mako_service::CloudEvent, serde_json::Error> {
    Ok(mako_service::CloudEvent::typed(
        mako_service::source("vertragd", tenant),
        bestellreferenz,
        payload,
    )?
    .extension("tenantid", tenant)
    .extension("correlationid", bestellung_id.to_string()))
}

/// Match the process in the envelope and payload without preferring either.
pub(crate) fn process_reference(ce: &Value) -> Option<&str> {
    let subject = ce.get("subject");
    let explicit = ce["data"].get("process_id");
    if matches!((subject, explicit), (Some(a), Some(b)) if a != b) {
        return None;
    }
    explicit
        .or(subject)?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

/// Only an explicit, consistent verdict can settle a contract component.
pub fn parse_mako_outcome(ce: &Value) -> Option<MakoOutcome> {
    let data = ce.get("data")?;
    let process_id = Some(process_reference(ce)?.to_owned());
    let accepted = match data.get("accepted") {
        Some(flag) => Some(flag.as_bool()?),
        None => None,
    };
    let verdict = match data.get("outcome") {
        Some(value) => Some(match value.as_str()? {
            "accepted" => true,
            "rejected" => false,
            _ => return None,
        }),
        None => None,
    };
    if matches!((accepted, verdict), (Some(a), Some(b)) if a != b) {
        return None;
    }
    let confirmed = match ce["type"].as_str()? {
        mako_events::mako::PROCESS_COMPLETED => accepted.or(verdict)?,
        mako_events::mako::APERAK_REJECTED if accepted.or(verdict) != Some(true) => false,
        _ => return None,
    };
    let malo_id = data
        .get("malo_id")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    // A process answer names its code as `antwortcode` beside the `codeliste`
    // that defines it; an APERAK rejection as `erc_code`.
    let erc_code = data
        .get("antwortcode")
        .or_else(|| data.get("erc_code"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let codeliste = data
        .get("codeliste")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let reason = data
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    Some(MakoOutcome {
        process_id,
        malo_id,
        confirmed,
        // Carried on a refusal only: a Bestätigung has no Ablehnungsgrund, and
        // leaving a stale one on it would put an ERC code beside an accepted
        // Marktlokation.
        antwortcode: erc_code.clone(),
        antwort_codeliste: codeliste.clone(),
        process_date: data
            .get("process_date")
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        erc_code: if confirmed { None } else { erc_code },
        codeliste: if confirmed { None } else { codeliste },
        reason: if confirmed { None } else { reason },
    })
}

pub struct MakoOutcome {
    pub process_id: Option<String>,
    pub malo_id: Option<String>,
    pub confirmed: bool,
    /// The Antwortcode of a refusal.
    pub erc_code: Option<String>,
    /// The Entscheidungsbaum or Codeliste that defines `erc_code`; a code
    /// means nothing without it.
    pub codeliste: Option<String>,
    pub reason: Option<String>,
    /// The answer's Antwortcode whatever the verdict — a Zustimmung's code
    /// distinguishes a plain one from one that moved the date (`E_3001` Z01).
    pub antwortcode: Option<String>,
    /// The Codeliste of [`Self::antwortcode`].
    pub antwort_codeliste: Option<String>,
    /// The date the process asked for, as `data.process_date` names it.
    pub process_date: Option<String>,
}

/// The contract a component belongs to, as its events name it: mako's ids and
/// the references the system that handed the contract over knows it by.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Vertragsbezug {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    /// The Kunde the contract is with — the customer number of the portfolio
    /// route.
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    /// The caller's contract reference, where the contract was created with one.
    pub erp_contract_id: Option<String>,
    /// The front end's order reference, where the contract came from an order.
    pub bestellreferenz: Option<String>,
}

/// One component of a contract.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct Komponentenbezug {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub komp_id: Uuid,
    pub sparte: String,
    pub malo_id: Option<String>,
    /// The day supply begins, as the contract holds it.
    #[schemars(extend("format" = "date"))]
    pub lieferbeginn: String,
}

/// Contract and component details carried by a Lieferbeginn confirmation.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct LieferbeginnBestaetigt {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
}

impl mako_service::EventPayload for LieferbeginnBestaetigt {
    const TYPE: &'static str = mako_events::vertrag::LIEFERBEGINN_BESTAETIGT;
}

/// Contract, component and market response for a refused Lieferbeginn.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct LieferbeginnAbgelehnt {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The grid operator's Antwortcode, where its answer carried one.
    pub antwortcode: Option<String>,
    /// The Entscheidungsbaum or Codeliste that defines `antwortcode`.
    pub codeliste: Option<String>,
    /// The answer's text, where it carried one.
    pub reason: Option<String>,
}

impl mako_service::EventPayload for LieferbeginnAbgelehnt {
    const TYPE: &'static str = mako_events::vertrag::LIEFERBEGINN_ABGELEHNT;
}

/// What ended a component's Lieferbeginn before supply began.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StornierungsAnlass {
    /// The receiver confirmed the Stornierung of the Anmeldung — UTILMD 55023
    /// (Strom) or 44023 (Gas). The market process is over.
    Marktantwort,
    /// The contract, or this component of it, was storniert in this service.
    /// An Anmeldung that already left for the market is not withdrawn by it
    /// and may still be answered.
    Vertragsstornierung,
}

/// Contract and component of a Lieferbeginn storniert before supply began,
/// with what ended it.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct LieferbeginnStorniert {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// Whether the market confirmed the Stornierung or the contract was
    /// storniert here; only `marktantwort` says the market process ended.
    pub anlass: StornierungsAnlass,
    /// The receiver's Antwortcode, where its answer carried one; always
    /// absent under `vertragsstornierung`.
    pub antwortcode: Option<String>,
    /// The Codeliste that defines `antwortcode`.
    pub codeliste: Option<String>,
}

impl mako_service::EventPayload for LieferbeginnStorniert {
    const TYPE: &'static str = mako_events::vertrag::LIEFERBEGINN_STORNIERT;
}

/// Which market process of a component the contract's end left with its
/// receiver. A component can have both at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Marktvorgang {
    /// The Anmeldung at the Netzbetreiber (UTILMD 55001 / 44001).
    Anmeldung,
    /// The Kündigung at the old supplier (UTILMD 55016 / 44016).
    KuendigungVorversorger,
}

/// Where the market process of a component stands that was already with the
/// market when the contract ended the component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StornoMarktprozess {
    /// No answer yet: the process is still to be storniert in `processd`.
    Offen,
    /// The receiver confirmed it — before the contract ended the component
    /// or after. An Anmeldung: the Marktlokation is zugeordnet to this
    /// Lieferant with no contract behind it. A Kündigung: the customer's old
    /// supply contract ends with no new one behind it. Either is still to be
    /// storniert in `processd`.
    Bestaetigt,
    /// The receiver refused the process or confirmed its Stornierung:
    /// nothing is left to do.
    Beendet,
}

impl StornoMarktprozess {
    /// Every variant.
    pub const ALL: &'static [Self] = &[Self::Offen, Self::Bestaetigt, Self::Beendet];

    #[must_use]
    pub const fn as_db(self) -> &'static str {
        match self {
            Self::Offen => "OFFEN",
            Self::Bestaetigt => "BESTAETIGT",
            Self::Beendet => "BEENDET",
        }
    }

    /// Parse the column value.
    #[must_use]
    pub fn from_db(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_db() == s)
    }

    /// Whether an answer moves a mark standing at `self` to `nach`: `OFFEN`
    /// moves to either answer, and `BESTAETIGT` only on to `BEENDET` — the
    /// confirmed Stornierung of a process its receiver had confirmed.
    #[must_use]
    pub const fn bewegt_sich_nach(self, nach: Self) -> bool {
        matches!(
            (self, nach),
            (Self::Offen, Self::Bestaetigt | Self::Beendet) | (Self::Bestaetigt, Self::Beendet)
        )
    }
}

/// The `data` of `de.mako.vertrag.stornierung.marktprozess`: the market
/// process of a component the contract ended, for the person who has to act
/// on it.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct StornierungMarktprozess {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// Whether `process_id` is the component's Anmeldung or its Kündigung
    /// beim Vorversorger. A component with both is announced once for each.
    pub vorgang: Marktvorgang,
    /// `processd`'s process of `vorgang`.
    pub process_id: String,
    pub stand: StornoMarktprozess,
    /// The Antwortcode of the answer `stand` rests on, where it carried one;
    /// always absent under `offen`.
    pub antwortcode: Option<String>,
    /// The Entscheidungsbaum or Codeliste that defines `antwortcode`.
    pub codeliste: Option<String>,
}

impl mako_service::EventPayload for StornierungMarktprozess {
    const TYPE: &'static str = mako_events::vertrag::STORNIERUNG_MARKTPROZESS;
}

/// Where one market process of a component the contract ended stands, and
/// what put it there.
pub(crate) struct Marktprozessstand<'a> {
    pub vorgang: Marktvorgang,
    pub stand: StornoMarktprozess,
    pub antwortcode: Option<String>,
    pub codeliste: Option<String>,
    /// The inbound event that moved it, where one did.
    pub cause: Option<&'a str>,
}

/// Announce, in the caller's transaction, where market process `s.vorgang`
/// of component `k` stands after the contract ended it.
///
/// # Errors
///
/// Storage and serialization errors.
#[must_use = "the announcement is part of the transaction"]
pub(crate) async fn storno_marktprozess_melden(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    k: &crate::pg::VertragskomponenteRow,
    s: Marktprozessstand<'_>,
) -> anyhow::Result<()> {
    let process_id = match s.vorgang {
        Marktvorgang::Anmeldung => k.mako_process_id.clone(),
        Marktvorgang::KuendigungVorversorger => k.kuendigung_process_id.clone(),
    }
    .ok_or_else(|| anyhow::anyhow!("component {} names no process of {:?}", k.id, s.vorgang))?;
    let fact = StornierungMarktprozess {
        vertrag: crate::pg::vertraege::vertragsbezug(tx, k.vertrag_id, tenant).await?,
        komponente: Komponentenbezug {
            komp_id: k.id,
            sparte: k.sparte.clone(),
            malo_id: k.malo_id.clone(),
            lieferbeginn: k.lieferbeginn.to_string(),
        },
        vorgang: s.vorgang,
        process_id,
        stand: s.stand,
        antwortcode: s.antwortcode,
        codeliste: s.codeliste,
    };
    let mut event = typed_event(k.vertrag_id, tenant, &fact)?;
    if let Some(cause) = s.cause {
        event = event.extension("causationid", cause);
    }
    mako_service::outbox::enqueue(&mut *tx, &event).await?;
    Ok(())
}

/// Contract and market details of an Ersatzversorgung start.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ErsatzversorgungBegonnen {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The day the Ersatzversorgung ends at the latest: „spätestens aber drei
    /// Monate nach Beginn" (§ 38 Abs. 4 Satz 1 EnWG).
    #[schemars(extend("format" = "date"))]
    pub ende: String,
    /// The household's name as the Netzbetreiber stated it (`NAD+Z67`, Kann)
    /// or as the contract's Kunde holds it; absent where neither names one.
    pub kunde_name: Option<String>,
    /// `55013` when the Netzbetreiber's Zuordnung opened it, `api` when it
    /// was created through the contract route.
    pub quelle: String,
}

/// The `data` of `de.mako.vertrag.zuordnung.beendet`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ZuordnungBeendet {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The last day of supply: the day before the Zuordnungsende the
    /// Netzbetreiber stated (`DTM+93`), now the component's Lieferende.
    #[schemars(extend("format" = "date"))]
    pub zuordnungsende: String,
    /// `SG4 STS+7` — why the Zuordnung ended.
    pub grund: String,
    /// `true` when another supplier takes the Marktlokation (`E03` Wechsel).
    pub wechsel: bool,
    /// The Netzbetreiber that sent the 55037 / 44037.
    pub netzbetreiber: String,
}

impl mako_service::EventPayload for ZuordnungBeendet {
    const TYPE: &'static str = mako_events::vertrag::ZUORDNUNG_BEENDET;
}

/// The `data` of `de.mako.vertrag.kuendigung-neulieferant.eingegangen`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct KuendigungNeulieferantEingegangen {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The new supplier that sent the Kündigung.
    pub neulieferant: String,
    /// The end it asks for (`DTM+93`); absent where it asks for the
    /// nächstmöglicher Termin.
    #[schemars(extend("format" = "date"))]
    pub kuendigung_zum: Option<String>,
    /// It asks for the nächstmöglicher Termin (`DTM+471`).
    pub naechstmoeglicher_termin: bool,
}

impl mako_service::EventPayload for KuendigungNeulieferantEingegangen {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG_NEULIEFERANT_EINGEGANGEN;
}

/// The `data` of `de.mako.vertrag.kuendigung-vorversorger.bestaetigt`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct KuendigungVorversorgerBestaetigt {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The previous supplier that confirmed.
    pub vorversorger_mp_id: String,
    /// The end of the old contract the Kündigung named.
    #[schemars(extend("format" = "date"))]
    pub kuendigung_zum: String,
    pub antwortcode: Option<String>,
    pub codeliste: Option<String>,
    /// Whether the Anmeldung went out (`angemeldet`) or waits (`gehalten`).
    pub reaktion: crate::kuendigung_vorversorger::Reaktion,
}

impl mako_service::EventPayload for KuendigungVorversorgerBestaetigt {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG_VORVERSORGER_BESTAETIGT;
}

/// The `data` of `de.mako.vertrag.kuendigung-vorversorger.abgelehnt`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct KuendigungVorversorgerAbgelehnt {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    pub vorversorger_mp_id: String,
    pub antwortcode: Option<String>,
    pub codeliste: Option<String>,
    pub reason: Option<String>,
    /// What the code means for the Anmeldung.
    pub klasse: Option<crate::kuendigung_vorversorger::Klasse>,
    pub reaktion: crate::kuendigung_vorversorger::Reaktion,
}

impl mako_service::EventPayload for KuendigungVorversorgerAbgelehnt {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG_VORVERSORGER_ABGELEHNT;
}

/// The `data` of `de.mako.vertrag.kuendigung-vorversorger.storniert`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct KuendigungVorversorgerStorniert {
    #[serde(flatten)]
    pub vertrag: Vertragsbezug,
    #[serde(flatten)]
    pub komponente: Komponentenbezug,
    /// The previous supplier that confirmed the Stornierung.
    pub vorversorger_mp_id: String,
    /// The end of the old contract the stornierte Kündigung named.
    #[schemars(extend("format" = "date"))]
    pub kuendigung_zum: String,
    pub antwortcode: Option<String>,
    pub codeliste: Option<String>,
    /// Always `gehalten`: a person releases or withdraws the Anmeldung.
    pub reaktion: crate::kuendigung_vorversorger::Reaktion,
}

impl mako_service::EventPayload for KuendigungVorversorgerStorniert {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG_VORVERSORGER_STORNIERT;
}

/// A typed `de.mako.vertrag.*` event of one contract: subject and `correlationid`
/// the Vertrag.
///
/// # Errors
///
/// The `serde_json` error if the payload cannot be encoded.
pub fn typed_event<P: mako_service::EventPayload>(
    vertrag_id: Uuid,
    tenant: &str,
    payload: &P,
) -> Result<mako_service::CloudEvent, serde_json::Error> {
    Ok(mako_service::CloudEvent::typed(
        mako_service::source("vertragd", tenant),
        vertrag_id.to_string(),
        payload,
    )?
    .extension("tenantid", tenant)
    .extension("correlationid", vertrag_id.to_string()))
}

/// The schema of every payload vertragd emits through a binding.
#[cfg(test)]
fn event_schemas() -> Vec<(&'static str, Value)> {
    vec![
        mako_service::cloudevent::event_schema::<crate::pg::gdpr::PartyErased>(),
        mako_service::cloudevent::event_schema::<crate::konto::Outcome>(),
        mako_service::cloudevent::event_schema::<ProductTransition<Aktiv>>(),
        mako_service::cloudevent::event_schema::<ProductTransition<KuendigungWiderrufen>>(),
        mako_service::cloudevent::event_schema::<ProductTransition<Gekuendigt>>(),
        mako_service::cloudevent::event_schema::<Kuendigung>(),
        mako_service::cloudevent::event_schema::<Tarifwechsel>(),
        mako_service::cloudevent::event_schema::<PreisgarantieHinterlegt>(),
        mako_service::cloudevent::event_schema::<Notice<PreisaenderungAnkuendigung>>(),
        mako_service::cloudevent::event_schema::<Notice<AutoerneuerungAnkuendigung>>(),
        mako_service::cloudevent::event_schema::<SupplyCreated>(),
        mako_service::cloudevent::event_schema::<SupplyEnded>(),
        mako_service::cloudevent::event_schema::<ExpiryNotice>(),
        mako_service::cloudevent::event_schema::<order::OrderChange<BestellungEingegangen>>(),
        mako_service::cloudevent::event_schema::<order::Acceptance>(),
        mako_service::cloudevent::event_schema::<order::OrderChange<BestellungAbgelehnt>>(),
        mako_service::cloudevent::event_schema::<withdrawal::Outcome>(),
        mako_service::cloudevent::event_schema::<TarifwechselGeplant>(),
        mako_service::cloudevent::event_schema::<order::MarketConfirmation>(),
        mako_service::cloudevent::event_schema::<order::MarketRefusal>(),
        mako_service::cloudevent::event_schema::<order::MarketWithdrawal>(),
        mako_service::cloudevent::event_schema::<StornierungMarktprozess>(),
        mako_service::cloudevent::event_schema::<EmergencySupplyStarted>(),
        mako_service::cloudevent::event_schema::<ZuordnungBeendet>(),
        mako_service::cloudevent::event_schema::<KuendigungVorversorgerBestaetigt>(),
        mako_service::cloudevent::event_schema::<KuendigungVorversorgerAbgelehnt>(),
        mako_service::cloudevent::event_schema::<KuendigungVorversorgerStorniert>(),
        mako_service::cloudevent::event_schema::<KuendigungNeulieferantEingegangen>(),
    ]
}

#[cfg(test)]
mod tests {
    /// `events/` holds the schema of every bound payload (`BLESS_MCP_SNAPSHOT=1`
    /// rewrites it).
    #[test]
    fn the_committed_event_schemas_are_current() {
        let schemas = super::event_schemas();
        let catalog: std::collections::BTreeSet<_> = mako_events::all()
            .iter()
            .copied()
            .filter(|t| t.starts_with("de.mako.vertrag.") || t.starts_with("de.mako.contract."))
            .collect();
        assert_eq!(
            schemas
                .iter()
                .map(|(ty, _)| *ty)
                .collect::<std::collections::BTreeSet<_>>(),
            catalog,
            "every vertragd event binds its emitted data to a schema"
        );
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        if let Err(e) = mako_service::cloudevent::compare_event_schemas(&dir, &schemas) {
            panic!("{e}");
        }
    }

    /// A process answer names its code as `antwortcode` with its `codeliste`;
    /// reading only `erc_code` leaves a refused Anmeldung without the reason
    /// the grid operator gave.
    #[test]
    fn a_refusals_antwortcode_and_codeliste_are_read() {
        let ce = serde_json::json!({
            "type": "de.mako.engine.process.completed",
            "data": { "process_id": "p", "accepted": false, "outcome": "rejected",
                      "antwortcode": "A02", "codeliste": "E_0622", "reason": "x" }
        });
        let outcome = super::parse_mako_outcome(&ce).expect("an outcome");
        assert!(!outcome.confirmed);
        assert_eq!(outcome.erc_code.as_deref(), Some("A02"));
        assert_eq!(outcome.codeliste.as_deref(), Some("E_0622"));

        let ok = serde_json::json!({
            "type": "de.mako.engine.process.completed",
            "data": { "process_id": "p", "accepted": true, "antwortcode": "A01",
                      "codeliste": "E_0622" }
        });
        let outcome = super::parse_mako_outcome(&ok).expect("an outcome");
        assert!(outcome.erc_code.is_none() && outcome.codeliste.is_none());
    }

    /// makod names the process in the CloudEvent `subject`, and marktd relays
    /// it unchanged: an outcome without `data.process_id` still finds its
    /// component, or a confirmed Anmeldung would never activate supply.
    #[test]
    fn the_process_is_read_from_the_subject() {
        let ce = serde_json::json!({
            "type": "de.mako.engine.process.completed",
            "subject": "0f8e3c1a-0000-4000-8000-000000000001",
            "data": { "accepted": true, "malo_id": "51238696012" }
        });
        let outcome = super::parse_mako_outcome(&ce).expect("an outcome");
        assert_eq!(
            outcome.process_id.as_deref(),
            Some("0f8e3c1a-0000-4000-8000-000000000001")
        );
    }

    /// Subscribers can find every emitted schema in the service's event table.
    #[test]
    fn the_emitted_event_table_lists_every_type_vertragd_emits() {
        let documented: std::collections::BTreeSet<_> = include_str!("events.rs")
            .lines()
            .filter_map(|line| line.strip_prefix("//! | `")?.split_once('`').map(|r| r.0))
            .collect();
        let emitted: std::collections::BTreeSet<_> = super::event_schemas()
            .into_iter()
            .map(|(ty, _)| ty)
            .collect();
        assert_eq!(documented, emitted);
    }
}
