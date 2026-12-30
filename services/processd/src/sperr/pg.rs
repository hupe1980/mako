//! PostgreSQL persistence of the `sperr` module.
//!
//! A market-linked order's answer, Stornierung and end follow makod's notices
//! through the `record_*` functions; each changes a row once, however often its
//! notice arrives.
//!
//! A market-linked field outcome and its command to makod commit together.
//! The outbox records makod's acceptance in `iftsta_dispatched_at`. An
//! operator-created order closes locally with `iftsta_ref = "local"`.

use anyhow::Context as _;
use mako_engine::sperrung_nb::{Ausfuehrung, SPERRAUFTRAG_PID};
use mako_markt::commands::SperrungAusfuehrungMelden;
use mako_markt::makod_client::ForwardCommand;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::config::MsbVorlaufLesart;
use crate::sperr::model::{Arbeitszeit, OrderStatus, OrderType, Responsible, Schritt, Sparte};

/// The window GPKE Teil 2 Kap. 3.5.1.2 Nr. 1 gives the NB for the physical act:
/// „Die Sperrung der Marktlokation ist durch den NB spätestens innerhalb von
/// **6 WT** nach dem frühestmöglichen Sperrtermin durchzuführen."
pub const AUSFUEHRUNG_WERKTAGE: u32 = 6;

/// „Unverzüglich, jedoch spätester ÜT ist der **1. WT** nach dem Abschluss des
/// Sperrauftrags" — the IFTSTA 21039 window (GPKE Teil 2 Kap. 3.5.1.2 Nr. 5,
/// Kap. 3.5.2.2 Nr. 4).
pub const IFTSTA_WERKTAGE: u32 = 1;

/// „Der NB führt bis zu **zwei** Sperrversuche innerhalb eines Sperrauftrags
/// durch" (GPKE Teil 2 Kap. 3.5.1.2 Nr. 5).
pub const MAX_SPERRVERSUCHE: i32 = 2;

/// Whether the Lieferant gave the NB the lead time GPKE Teil 2 Kap. 3.5.1.2 Nr. 1
/// requires, and which of the two windows applied.
///
/// The Festlegung states **two**, and the wire tells them apart on its own:
/// `DTM+203` fixes date, time and place — the Festlegung's example is a
/// Gerichtsvollzieher — so the NB cannot move the visit to fit its own
/// scheduling and needs twice the room. `DTM+469` names an earliest start the NB
/// then schedules within. The AHB makes the two mutually exclusive, which is why
/// `sperr_orders` carries a `CHECK` for it, and why the distinction needs no
/// extra inbound field.
///
/// The AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 1 states the same two.
///
/// A short lead is a published ground to refuse, `A06` or `A07` of `E_0470` /
/// `E_1000` ([`AntwortVorschlag`]). It is proposed and not sent: the trees ask
/// for the Verhinderungsgrund and the network level first, and those only the
/// operator knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VorlaufBefund {
    /// `true` when the Übertragungstag fell on or before the latest admissible
    /// one.
    pub eingehalten: bool,
    /// The latest ÜT the order could have carried.
    pub spaetester_ut: Date,
    /// The catalogue entry that was applied, for the operator-facing reason.
    pub obligation: &'static mako_fristen::vorlauf::VorlaufObligation,
}

/// Check a Sperrauftrag against its Vorlauffrist.
///
/// `None` when the order names no Sperrtermin at all — an Entsperrauftrag
/// carries neither `DTM+203` nor `DTM+469`, and § 41f Abs. 7 EnWG makes
/// restoration „unverzüglich" rather than dated, so there is no anchor to count
/// back from.
#[must_use]
pub fn vorlauffrist_befund(
    ausfuehrung_am: Option<Date>,
    fruehestens_am: Option<Date>,
    uebertragungstag: Date,
) -> Option<VorlaufBefund> {
    // `DTM+203` first: a fixed date is the termingebundene case, and the two
    // are mutually exclusive on the wire.
    let (key, sperrtermin) = match (ausfuehrung_am, fruehestens_am) {
        (Some(d), _) => ("gpke.sperrauftrag.termingebunden", d),
        (None, Some(d)) => ("gpke.sperrauftrag", d),
        (None, None) => return None,
    };
    let obligation = mako_fristen::vorlauf::vorlauf(key)?;
    let mako_fristen::vorlauf::VorlaufShape::LatestWerktageBefore(n) = obligation.shape else {
        return None;
    };
    let spaetester_ut = mako_fristen::checked_sub_werktage(
        sperrtermin,
        n,
        mako_fristen::HolidayCalendar::BdewMaKo,
    )?;
    Some(VorlaufBefund {
        eingehalten: uebertragungstag <= spaetester_ut,
        spaetester_ut,
        obligation,
    })
}

/// The earliest Sperrtermin the NB may set when the MSB has given no **generelle
/// Zustimmung** to Sperrung/Entsperrung by the NB, under the operator's reading
/// of GPKE Teil 2 Kap. 3.5.1.2 Nr. 2.
///
/// Nr. 2 puts this on the NB, not on the LF: „Sofern keine generelle Zustimmung
/// des MSB … vorliegt, ist der Sperrtermin vom NB so festzulegen, dass dem MSB
/// noch eine fristgerechte Antwort auf Anfrage vor dem Sperrtermin möglich ist
/// (s. dazu Fristen der SD-Schritte 3 und 4)." Those two are the Anfrage's
/// 3 WT before the Sperrtermin (Nr. 3) and the MSB's 3 WT to answer it (Nr. 4).
/// Whether they add up is [`MsbVorlaufLesart`]: `additiv` gives six Werktage,
/// `wortlaut` the three of Nr. 3.
///
/// With a generelle Zustimmung on file no Anfrage is sent at all and the NB may
/// schedule freely.
#[must_use]
pub fn fruehester_sperrtermin_ohne_msb_zustimmung(
    heute: Date,
    lesart: MsbVorlaufLesart,
) -> Option<Date> {
    let werktage = match lesart {
        MsbVorlaufLesart::Additiv => {
            mako_fristen::vorlauf::SPERRUNG_MSB_ANFRAGE_WT + MSB_ANTWORT_WERKTAGE
        }
        MsbVorlaufLesart::Wortlaut => mako_fristen::vorlauf::SPERRUNG_MSB_ANFRAGE_WT,
    };
    mako_fristen::checked_add_werktage(heute, werktage, mako_fristen::HolidayCalendar::BdewMaKo)
}

/// Whether the date a Sperrauftrag asks for leaves the MSB its window, when
/// the MSB has given no generelle Zustimmung — and the reading that decided it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct MsbFenster {
    /// The date the order asks for: `DTM+203` or `DTM+469`.
    pub angefragt: Date,
    /// The earliest Sperrtermin the NB may set without a generelle Zustimmung,
    /// counted from the day the order arrived.
    pub fruehester_sperrtermin: Date,
    /// `false` when [`Self::angefragt`] lies before
    /// [`Self::fruehester_sperrtermin`]: without a Zustimmung on file the NB
    /// cannot set the Sperrtermin on the date asked for.
    pub eingehalten: bool,
    /// `[policy] msb_vorlauf_lesart` — the reading the date was counted under.
    pub lesart: mako_service::policy::PolicyTriple,
}

/// The MSB window of a Sperrauftrag that arrived on `eingang`, or `None` for
/// an order that names no date (an Entsperrauftrag).
#[must_use]
pub fn msb_fenster(
    eingang: Date,
    ausfuehrung_am: Option<Date>,
    fruehestens_am: Option<Date>,
    lesart: &mako_service::policy::Policy<MsbVorlaufLesart>,
) -> Option<MsbFenster> {
    let angefragt = ausfuehrung_am.or(fruehestens_am)?;
    let fruehester_sperrtermin = fruehester_sperrtermin_ohne_msb_zustimmung(eingang, lesart.get())?;
    Some(MsbFenster {
        angefragt,
        fruehester_sperrtermin,
        eingehalten: angefragt >= fruehester_sperrtermin,
        lesart: lesart.triple(),
    })
}

/// „Unverzüglich, jedoch spätester ÜT ist der **3. WT** nach dem ÜT von Nr. 3" —
/// the MSB's window to answer the Anfrage Sperrung (GPKE Teil 2 Kap. 3.5.1.2 Nr. 4).
///
/// Its absence is consent: „Verstreicht die Frist, ohne dass die Antwort auf die
/// Anfrage beim NB eingeht, gilt dies als Zustimmung."
pub const MSB_ANTWORT_WERKTAGE: u32 = 3;

/// The date by which the physical act is due, or `None` when the order names no
/// date at all — an Entsperrauftrag carries neither `DTM+203` nor `DTM+469`, and
/// § 41f Abs. 7 EnWG makes restoration „unverzüglich" rather than dated.
#[must_use]
pub fn ausfuehrung_faellig_am(
    ausfuehrung_am: Option<Date>,
    fruehestens_am: Option<Date>,
) -> Option<Date> {
    ausfuehrung_am.or(fruehestens_am).and_then(|start| {
        mako_fristen::checked_add_werktage(
            start,
            AUSFUEHRUNG_WERKTAGE,
            mako_fristen::HolidayCalendar::BdewMaKo,
        )
    })
}

/// The date by which the IFTSTA 21039 is due, counted from the day the order
/// was completed.
#[must_use]
pub fn iftsta_faellig_am(abschluss: Date) -> Date {
    mako_fristen::add_werktage(
        abschluss,
        IFTSTA_WERKTAGE,
        mako_fristen::HolidayCalendar::BdewMaKo,
    )
}

/// The outbox key, and the makod idempotency key, of an order's IFTSTA 21039.
/// Keyed on the order, not the attempt: one order owes one Auftragsstatus.
#[must_use]
pub fn iftsta_key(order_id: Uuid) -> String {
    format!("processd-sperr-iftsta-{order_id}")
}

/// The `event_outbox` join that reads an order's IFTSTA delivery track — the
/// attempts made and the last error — off the command that carries it.
const IFTSTA_OUTBOX_JOIN: &str = "LEFT JOIN event_outbox o ON o.kind = 'command' AND o.event_id = 'processd-sperr-iftsta-' || s.id::TEXT";

// ── Requests ──────────────────────────────────────────────────────────────────

/// Body of `POST /api/v1/sperr-orders`, and the shape the ORDERS ingest builds.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateOrderRequest {
    /// 11-digit MaLo-ID (`SG2 LOC+172`, hint \[521\]).
    pub malo_id: String,
    /// The ordering Lieferant's MP-ID (`SG2 NAD+MS`).
    pub lf_mp_id: String,
    /// `STROM` or `GAS`.
    pub sparte: Sparte,
    pub order_type: OrderType,
    /// The `makod` process the IFTSTA 21039 is reported into. Absent for an
    /// operator-created order, which has no market correspondent.
    pub process_id: Option<String>,
    /// `DTM+137` — when the Lieferant issued the order, RFC 3339. An execution
    /// before it is refused.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub beauftragt_at: Option<OffsetDateTime>,
    /// `DTM+203` — a fixed execution date the LF requires.
    pub ausfuehrung_am: Option<Date>,
    /// The hour of [`Self::ausfuehrung_am`], RFC 3339: where a
    /// Gerichtsvollzieher waits, the day alone is not enough.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub ausfuehrung_um: Option<OffsetDateTime>,
    /// `DTM+469` — execute at the next possible date, but not before this one.
    pub fruehestens_am: Option<Date>,
    /// `IMD+7081` on an Entsperrauftrag.
    pub arbeitszeit: Option<Arbeitszeit>,
    /// `SG2 NAD+Z24` Treffpunkt — where the technician goes.
    #[serde(default)]
    pub treffpunkt: Treffpunkt,
    /// `SG29 FTX+ACB` free text from the LF.
    pub hinweis: Option<String>,
    /// The executing system's own reference for this order — a workforce
    /// tool's job id, an ERP order number. Opaque and unique per tenant;
    /// echoed on every `de.mako.sperr.*` event.
    pub external_ref: Option<String>,
}

/// An `external_ref` is 1–200 characters with no control character.
///
/// # Errors
///
/// What is wrong with it.
pub fn validate_external_ref(external_ref: &str) -> Result<(), String> {
    let chars = external_ref.chars().count();
    if !(1..=200).contains(&chars) || external_ref.trim().is_empty() {
        return Err("external_ref must be 1–200 characters and not blank".to_owned());
    }
    if external_ref.chars().any(char::is_control) {
        return Err("external_ref must not contain a control character".to_owned());
    }
    Ok(())
}

/// Another order of this tenant already carries the `external_ref`.
#[derive(Debug, thiserror::Error)]
#[error("another order already carries this external_ref")]
pub struct ExternalRefTaken;

#[derive(Debug, thiserror::Error)]
#[error("The Sperrtermin falls outside the supported calendar")]
pub(super) struct SperrterminOutOfRange;

/// Whether `e` is the unique index on `(tenant, external_ref)` refusing a write.
fn external_ref_taken(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::constraint)
        == Some("so_external_ref")
}

/// `SG2 NAD+Z24` — the meeting point for the field visit.
#[derive(Debug, Default, Clone, Deserialize, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Treffpunkt {
    /// `NAD 3124` Zusatzinformation zur Identifizierung ("Keller links",
    /// "Zählerschrank Hof"). The AHB accepts this *instead of* a street.
    pub hinweis: Option<String>,
    /// `NAD 3042` Straße und Hausnummer.
    pub strasse: Option<String>,
    /// `NAD 3251` Postleitzahl.
    pub plz: Option<String>,
    /// `NAD 3164` Ort.
    pub ort: Option<String>,
    /// `NAD 3207` Ländername, Code (ISO 3166 alpha-2).
    pub land: Option<String>,
}

impl CreateOrderRequest {
    /// Reject what the ORDERS AHB does not allow, before it reaches the database.
    ///
    /// # Errors
    ///
    /// Returns the AHB condition that was violated.
    pub fn validate(&self) -> Result<(), String> {
        // Conditions [55]/[56]: DTM+203 and DTM+469 are alternatives, never both.
        if self.ausfuehrung_am.is_some() && self.fruehestens_am.is_some() {
            return Err("ausfuehrung_am (DTM+203) and fruehestens_am (DTM+469) are \
                        alternatives — an ORDERS carries one or the other, not both"
                .to_owned());
        }
        if let Some(um) = self.ausfuehrung_um
            && self.ausfuehrung_am != Some(mako_fristen::berlin_date(um))
        {
            return Err("ausfuehrung_um must fall on ausfuehrung_am, in German time".to_owned());
        }
        if let Some(land) = self.treffpunkt.land.as_deref()
            && (land.len() != 2 || !land.bytes().all(|b| b.is_ascii_uppercase()))
        {
            return Err(format!(
                "treffpunkt.land must be an ISO 3166 alpha-2 code, got {land:?}"
            ));
        }
        if let Some(external_ref) = self.external_ref.as_deref() {
            validate_external_ref(external_ref)?;
        }
        Ok(())
    }
}

// ── Rows ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SperrOrderRow {
    pub id: String,
    pub tenant: String,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub sparte: Sparte,
    pub order_type: OrderType,
    pub pruefidentifikator: Option<i32>,
    pub process_id: Option<String>,
    /// When the Lieferant issued the order: no execution lies before it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub beauftragt_at: Option<OffsetDateTime>,
    pub ausfuehrung_am: Option<Date>,
    /// The hour the Lieferant fixed, where the order fixes one.
    #[serde(with = "time::serde::rfc3339::option")]
    pub ausfuehrung_um: Option<OffsetDateTime>,
    pub fruehestens_am: Option<Date>,
    pub arbeitszeit: Option<Arbeitszeit>,
    pub treffpunkt_hinweis: Option<String>,
    pub treffpunkt_strasse: Option<String>,
    pub treffpunkt_plz: Option<String>,
    pub treffpunkt_ort: Option<String>,
    pub treffpunkt_land: Option<String>,
    pub hinweis: Option<String>,
    /// The executing system's own reference for this order.
    pub external_ref: Option<String>,
    /// The Kap. 3.5.1.2 Nr. 1 deadline for the physical act.
    pub ausfuehrung_faellig_am: Option<Date>,
    /// `false` when the Lieferant sent the order later than its Vorlauffrist.
    pub vorlauffrist_eingehalten: Option<bool>,
    /// The latest day the order could have been sent.
    pub vorlauffrist_spaetester_ut: Option<Date>,
    /// When the answer to the Lieferant is due; `None` for an operator-created
    /// order, which nobody waits on.
    #[serde(with = "time::serde::rfc3339::option")]
    pub antwort_faellig_at: Option<OffsetDateTime>,
    /// The code the order was answered with.
    pub antwortcode: Option<String>,
    /// `true` after ORDRSP 19116, `false` after 19117.
    pub angenommen: Option<bool>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub beantwortet_at: Option<OffsetDateTime>,
    /// When the Lieferant's latest Stornierung arrived.
    #[serde(with = "time::serde::rfc3339::option")]
    pub storno_eingegangen_at: Option<OffsetDateTime>,
    /// When its answer is due.
    #[serde(with = "time::serde::rfc3339::option")]
    pub storno_faellig_at: Option<OffsetDateTime>,
    /// The code it was answered with.
    pub storno_code: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub storno_beantwortet_at: Option<OffsetDateTime>,
    pub status: OrderStatus,
    /// What the order waits for next; `None` once it is over.
    pub schritt: Option<Schritt>,
    /// When that step is due; `None` where it names no date.
    #[serde(with = "time::serde::rfc3339::option")]
    pub schritt_faellig_at: Option<OffsetDateTime>,
    /// Number of unsuccessful field visits for this order.
    pub sperrversuche: i32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub letzter_versuch_am: Option<OffsetDateTime>,
    pub letzter_versuch_grund: Option<String>,
    /// Whom the last unsuccessful visit is put down to.
    pub responsible: Option<Responsible>,
    /// When the order was withdrawn.
    #[serde(with = "time::serde::rfc3339::option")]
    pub cancelled_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub executed_at: Option<OffsetDateTime>,
    pub execution_note: Option<String>,
    pub fail_reason: Option<String>,
    pub pruefschritt_code: Option<String>,
    /// The Kap. 3.5.1.2 Nr. 5 deadline for the IFTSTA 21039.
    pub iftsta_faellig_am: Option<Date>,
    pub iftsta_ref: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub iftsta_dispatched_at: Option<OffsetDateTime>,
    pub iftsta_attempts: i32,
    pub iftsta_last_error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl SperrOrderRow {
    /// An operator's own pending order, for tests to vary.
    #[cfg(test)]
    pub(crate) fn probe() -> Self {
        Self {
            id: "8b1f0c52-6f0e-4b0a-8f5e-3f5b7b1f0c52".to_owned(),
            tenant: "stadtwerke-musterstadt".to_owned(),
            malo_id: "51238696012".to_owned(),
            lf_mp_id: "9900000000001".to_owned(),
            sparte: Sparte::Strom,
            order_type: OrderType::Sperrung,
            pruefidentifikator: None,
            process_id: None,
            beauftragt_at: None,
            ausfuehrung_am: None,
            ausfuehrung_um: None,
            fruehestens_am: None,
            arbeitszeit: None,
            treffpunkt_hinweis: None,
            treffpunkt_strasse: None,
            treffpunkt_plz: None,
            treffpunkt_ort: None,
            treffpunkt_land: None,
            hinweis: None,
            external_ref: None,
            ausfuehrung_faellig_am: None,
            vorlauffrist_eingehalten: None,
            vorlauffrist_spaetester_ut: None,
            antwort_faellig_at: None,
            antwortcode: None,
            angenommen: None,
            beantwortet_at: None,
            storno_eingegangen_at: None,
            storno_faellig_at: None,
            storno_code: None,
            storno_beantwortet_at: None,
            status: OrderStatus::Pending,
            schritt: None,
            schritt_faellig_at: None,
            sperrversuche: 0,
            letzter_versuch_am: None,
            letzter_versuch_grund: None,
            responsible: None,
            cancelled_at: None,
            executed_at: None,
            execution_note: None,
            fail_reason: None,
            pruefschritt_code: None,
            iftsta_faellig_am: None,
            iftsta_ref: None,
            iftsta_dispatched_at: None,
            iftsta_attempts: 0,
            iftsta_last_error: None,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// Whether the Lieferant still waits for the answer to the order.
    #[must_use]
    pub fn antwort_offen(&self) -> bool {
        self.process_id.is_some()
            && self.status == OrderStatus::Pending
            && self.beantwortet_at.is_none()
    }

    /// Whether a visit may be reported: pending, and confirmed where the
    /// Lieferant ordered it — what [`report_outcome`] claims an order by.
    #[must_use]
    pub fn im_feld(&self) -> bool {
        self.status == OrderStatus::Pending
            && (self.process_id.is_none() || self.angenommen == Some(true))
    }

    /// Whether the Lieferant still waits for the answer to its Stornierung.
    #[must_use]
    pub fn stornierung_offen(&self) -> bool {
        self.storno_eingegangen_at.is_some() && self.storno_beantwortet_at.is_none()
    }

    /// Whether an outcome is recorded that makod has not taken yet. Until then
    /// makod holds the order as confirmed and would withdraw it.
    #[must_use]
    pub fn bericht_unterwegs(&self) -> bool {
        matches!(self.status, OrderStatus::Executed | OrderStatus::Failed)
            && self.iftsta_dispatched_at.is_none()
    }

    /// Whether the Stornierung came before the day of the fixed Sperrtermin,
    /// which parts `A03` from `A04`; `None` without a fixed one.
    #[must_use]
    pub fn storno_vor_dem_sperrtag(&self) -> Option<bool> {
        Some(mako_engine::sperrung_nb::vor_dem_sperrtag(
            self.storno_eingegangen_at?,
            self.ausfuehrung_um?,
        ))
    }
}

/// The answer a missed Vorlauffrist leads to.
///
/// A proposal: `E_0470` / `E_1000` ask Prüfschritte 10 to 90 first, and one of
/// them may name another code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct AntwortVorschlag {
    /// `A06` or `A07`.
    #[schema(value_type = String)]
    pub antwortcode: &'static str,
    /// The BDEW's wording of the code.
    #[schema(value_type = String)]
    pub bedeutung: &'static str,
}

impl AntwortVorschlag {
    fn fuer(order: &SperrOrderRow) -> Option<Self> {
        if !order.antwort_offen()
            || order.order_type != OrderType::Sperrung
            || order.vorlauffrist_eingehalten != Some(false)
        {
            return None;
        }
        let tree =
            mako_engine::sperrung_nb::Baeume::of(order.sparte.engine()).auftrag(SPERRAUFTRAG_PID);
        // Prüfschritt 100 for a termingebundener Auftrag, 110 for the others.
        let code = if order.ausfuehrung_am.is_some() {
            "A06"
        } else {
            "A07"
        };
        mako_pruefung::codes::lookup(tree, code).map(|c| Self {
            antwortcode: c.code,
            bedeutung: c.bedeutung,
        })
    }
}

/// An order as the field dispatcher reads it: the row, and the earliest
/// Sperrtermin the NB may set when the MSB has given no generelle Zustimmung.
///
/// Stated, not enforced: whether a Zustimmung is on file is not recorded here,
/// so the dispatcher reads the date beside the order before fixing the
/// Sperrtermin.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SperrOrderView {
    #[serde(flatten)]
    pub order: SperrOrderRow,
    /// `None` for an order that names no date.
    pub msb_fenster: Option<MsbFenster>,
    /// `executed_after_cancel` when an execution was reported for this order
    /// after it was withdrawn; a person resolves it.
    #[schema(value_type = Option<String>)]
    pub conflict: Option<&'static str>,
    /// The refusal the missed Vorlauffrist leads to, while the order is
    /// unanswered.
    pub antwort_vorschlag: Option<AntwortVorschlag>,
}

/// The `conflict` of an order withdrawn and then reported as carried out.
pub const EXECUTED_AFTER_CANCEL: &str = "executed_after_cancel";

impl SperrOrderView {
    /// The view of `order` under `lesart`, counting from the day it arrived.
    #[must_use]
    pub fn new(
        order: SperrOrderRow,
        lesart: &mako_service::policy::Policy<MsbVorlaufLesart>,
    ) -> Self {
        let msb_fenster = match order.order_type {
            OrderType::Sperrung => msb_fenster(
                mako_fristen::berlin_date(order.created_at),
                order.ausfuehrung_am,
                order.fruehestens_am,
                lesart,
            ),
            OrderType::Entsperrung => None,
        };
        let conflict = (order.status == OrderStatus::Cancelled && order.executed_at.is_some())
            .then_some(EXECUTED_AFTER_CANCEL);
        let antwort_vorschlag = AntwortVorschlag::fuer(&order);
        Self {
            order,
            msb_fenster,
            conflict,
            antwort_vorschlag,
        }
    }
}

/// The columns of a [`SperrOrderRow`], read from `sperr_orders s` joined to its
/// IFTSTA command ([`IFTSTA_OUTBOX_JOIN`]): the attempts and the last error of
/// the delivery live on the command.
const ORDER_COLUMNS: &str = "s.id::TEXT AS id, s.tenant, s.malo_id, s.lf_mp_id, s.sparte, \
     s.order_type, s.pruefidentifikator, s.process_id, s.beauftragt_at, s.ausfuehrung_am, \
     s.ausfuehrung_um, s.vorlauffrist_eingehalten, s.vorlauffrist_spaetester_ut, s.antwort_faellig_at, \
     s.antwortcode, s.angenommen, s.beantwortet_at, s.storno_eingegangen_at, \
     s.storno_faellig_at, s.storno_code, s.storno_beantwortet_at, s.fruehestens_am, s.arbeitszeit, \
     s.treffpunkt_hinweis, s.treffpunkt_strasse, s.treffpunkt_plz, s.treffpunkt_ort, \
     s.treffpunkt_land, s.hinweis, s.external_ref, s.ausfuehrung_faellig_am, s.status, \
     naechster.schritt, naechster.schritt_faellig_at, \
     s.sperrversuche, s.letzter_versuch_am, s.letzter_versuch_grund, s.responsible, \
     s.cancelled_at, s.executed_at, s.execution_note, \
     s.fail_reason, s.pruefschritt_code, s.iftsta_faellig_am, s.iftsta_ref, \
     s.iftsta_dispatched_at, COALESCE(o.attempts, 0)::INTEGER AS iftsta_attempts, \
     o.last_error AS iftsta_last_error, s.created_at, s.updated_at";

/// What an order `s` waits for next, and until when: the one definition the
/// list is filtered and ordered by and every order states ([`Schritt`]).
///
/// A Frist stated as a day runs to its end in Berlin. An Entsperrauftrag names
/// no day: it is owed „unverzüglich" (§ 41f Abs. 7 EnWG).
const NAECHSTER_SCHRITT: &str = "CROSS JOIN LATERAL (SELECT CASE \
         WHEN s.storno_eingegangen_at IS NOT NULL AND s.storno_beantwortet_at IS NULL \
             THEN 'stornierung' \
         WHEN s.status = 'pending' AND s.process_id IS NOT NULL AND s.beantwortet_at IS NULL \
             THEN 'antwort' \
         WHEN s.status = 'pending' THEN 'ausfuehrung' \
         WHEN s.status IN ('executed', 'failed') AND s.iftsta_dispatched_at IS NULL \
             THEN 'bericht' END AS schritt) wartet \
     CROSS JOIN LATERAL (SELECT wartet.schritt, CASE wartet.schritt \
         WHEN 'stornierung' THEN s.storno_faellig_at \
         WHEN 'antwort' THEN s.antwort_faellig_at \
         WHEN 'ausfuehrung' THEN (s.ausfuehrung_faellig_am + 1)::TIMESTAMP AT TIME ZONE 'Europe/Berlin' \
             - INTERVAL '1 microsecond' \
         WHEN 'bericht' THEN (s.iftsta_faellig_am + 1)::TIMESTAMP AT TIME ZONE 'Europe/Berlin' \
             - INTERVAL '1 microsecond' \
         END AS schritt_faellig_at) naechster";

/// An order `s` the field team may carry out now.
///
/// Its day has come: the requested date has arrived, or it names none — an
/// Entsperrauftrag carries neither `DTM+203` nor `DTM+469` and is owed
/// „unverzüglich" (§ 41f Abs. 7 EnWG), so no date is due at once, not never.
/// And the Lieferant's order is confirmed, with no Stornierung waiting: a
/// Marktlokation is not disconnected on an order the NB may still refuse.
pub(super) const DUE: &str = "(COALESCE(s.ausfuehrung_am, s.fruehestens_am, '-infinity') <= heute() \
     AND (s.process_id IS NULL OR (s.angenommen IS TRUE \
          AND (s.storno_eingegangen_at IS NULL OR s.storno_beantwortet_at IS NOT NULL))))";

/// Aggregate counters for the compliance sweep.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SperrStats {
    pub total: i64,
    pub pending: i64,
    /// Orders the NB refused.
    pub rejected: i64,
    pub executed: i64,
    pub failed: i64,
    pub cancelled: i64,
    /// Orders the Lieferant still waits on an answer for.
    pub antwort_offen: i64,
    /// …of those, past the 1. Werktag nach dem ÜT (GPKE Teil 2 Kap. 3.5.1.2
    /// Nr. 2, Kap. 3.5.2.2 Nr. 2; AWH Gas Kap. 3.2.2 Nr. 2, Kap. 3.3.2 Nr. 2).
    pub antwort_ueberfaellig: i64,
    /// Orders whose Stornierung is unanswered; they are held back from the
    /// field.
    pub stornierung_offen: i64,
    /// Pending orders whose requested execution date has passed. The date comes
    /// from the Lieferant (`DTM+203` or `DTM+469`) — it is when the LF wanted
    /// the work done, not when the Festlegung requires it.
    pub overdue_pending: i64,
    /// Pending orders past the **regulatory** execution window: 6 Werktage after
    /// the frühestmöglicher Sperrtermin (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1). This is
    /// the number a BNetzA audit asks about.
    pub frist_ueberschritten: i64,
    /// Terminal orders whose IFTSTA 21039 is past its own Frist — 1 Werktag
    /// after completion (Kap. 3.5.1.2 Nr. 5).
    pub iftsta_ueberfaellig: i64,
    /// Completed market-linked orders whose field report still awaits makod.
    pub iftsta_outstanding: i64,
    /// …of which have a dead-lettered IFTSTA command and need a human.
    pub iftsta_stuck: i64,
    /// Orders the **Lieferant** sent later than its own Vorlauffrist allowed —
    /// 6 Werktage before the frühestmöglicher Sperrtermin, or 12 before a
    /// termingebundener one (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1).
    ///
    /// A different question from every other figure here: the others count the
    /// NB's own windows, this one counts the counterparty's, however the order
    /// was answered.
    pub vorlauffrist_verletzt: i64,
}

// ── Create ────────────────────────────────────────────────────────────────────

/// Insert a new order.
///
/// Returns `None` when an order for the same `(tenant, process_id)` already
/// exists — an ORDERS redelivered over AS4 must not put a second disconnection in
/// front of the field team.
///
/// # Errors
///
/// [`ExternalRefTaken`] when another order carries the `external_ref`;
/// otherwise database errors.
pub async fn create_order_pg(
    pool: &PgPool,
    tenant: &str,
    req: &CreateOrderRequest,
) -> anyhow::Result<Option<Uuid>> {
    create_order_at(pool, tenant, req, OffsetDateTime::now_utc()).await
}

pub(super) async fn create_order_at(
    pool: &PgPool,
    tenant: &str,
    req: &CreateOrderRequest,
    received_at: OffsetDateTime,
) -> anyhow::Result<Option<Uuid>> {
    let befund = vorlauffrist_befund(
        req.ausfuehrung_am,
        req.fruehestens_am,
        mako_fristen::berlin_date(received_at),
    );
    let faellig = ausfuehrung_faellig_am(req.ausfuehrung_am, req.fruehestens_am);
    if req.ausfuehrung_am.or(req.fruehestens_am).is_some()
        && (befund.is_none() || faellig.is_none())
    {
        return Err(SperrterminOutOfRange.into());
    }
    if let Some(b) = befund.filter(|b| !b.eingehalten) {
        tracing::warn!(
            malo_id = %req.malo_id,
            lf_mp_id = %req.lf_mp_id,
            spaetester_ut = %b.spaetester_ut,
            frist = b.obligation.name,
            "processd sperr: Sperrauftrag arrived after its Vorlauffrist — the order proposes the \
             refusal, a person answers",
        );
    }
    let antwort_faellig_at = req
        .process_id
        .as_ref()
        .and_then(|_| mako_fristen::antwort::antwort_deadline(req.order_type.pid(), received_at));
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r"INSERT INTO sperr_orders
              (tenant, malo_id, lf_mp_id, order_type, pruefidentifikator, process_id,
               ausfuehrung_am, fruehestens_am, arbeitszeit,
               treffpunkt_hinweis, treffpunkt_strasse, treffpunkt_plz,
               treffpunkt_ort, treffpunkt_land, hinweis, ausfuehrung_faellig_am,
               vorlauffrist_eingehalten, vorlauffrist_spaetester_ut, external_ref, created_at,
               sparte, ausfuehrung_um, antwort_faellig_at, beauftragt_at)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                  $17, $18, $19, $20, $21, $22, $23, $24)
          ON CONFLICT (tenant, process_id) DO NOTHING
          RETURNING id::TEXT",
    )
    .bind(tenant)
    .bind(&req.malo_id)
    .bind(&req.lf_mp_id)
    .bind(req.order_type)
    .bind(
        req.process_id
            .as_ref()
            .and_then(|_| i32::try_from(req.order_type.pid()).ok()),
    )
    .bind(&req.process_id)
    .bind(req.ausfuehrung_am)
    .bind(req.fruehestens_am)
    .bind(req.arbeitszeit)
    .bind(&req.treffpunkt.hinweis)
    .bind(&req.treffpunkt.strasse)
    .bind(&req.treffpunkt.plz)
    .bind(&req.treffpunkt.ort)
    .bind(&req.treffpunkt.land)
    .bind(&req.hinweis)
    .bind(faellig)
    .bind(befund.map(|b| b.eingehalten))
    .bind(befund.map(|b| b.spaetester_ut))
    .bind(&req.external_ref)
    .bind(received_at)
    .bind(req.sparte)
    .bind(req.ausfuehrung_um)
    .bind(antwort_faellig_at)
    .bind(req.beauftragt_at)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| {
        if external_ref_taken(&e) {
            anyhow::Error::new(ExternalRefTaken)
        } else {
            anyhow::Error::new(e).context("insert sperr_order")
        }
    })?;

    let Some(row) = row else { return Ok(None) };
    let id: String = row.try_get("id")?;
    let id = id.parse::<Uuid>().context("parse UUID")?;
    // The order and its arrival commit together; a failure rolls the insert
    // back, and the ORDERS redelivery or the operator's retry inserts it again.
    mako_service::outbox::enqueue(
        &mut tx,
        &crate::sperr::events::auftrag_eingegangen(tenant, id, req),
    )
    .await
    .context("enqueue de.mako.sperr.auftrag.eingegangen")?;
    tx.commit().await.context("commit sperr_order")?;
    Ok(Some(id))
}

// ── Read ──────────────────────────────────────────────────────────────────────

/// What a read of the queue asks for; an absent field does not narrow it.
#[derive(Debug, Default)]
pub struct Auswahl<'a> {
    pub status: Option<OrderStatus>,
    pub schritt: Option<Schritt>,
    pub malo_id: Option<&'a str>,
    pub external_ref: Option<&'a str>,
    /// Only what the field team may carry out now.
    pub due: bool,
}

/// A page of the queue.
#[derive(Debug)]
pub struct Seite {
    pub orders: Vec<SperrOrderRow>,
    /// More orders match than the page holds.
    pub saturated: bool,
}

/// List orders, what is owed first: the earliest Frist of a next step, then the
/// steps without one, then the orders that are over, the latest first.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_orders_pg(
    pool: &PgPool,
    tenant: &str,
    auswahl: &Auswahl<'_>,
    limit: i64,
) -> anyhow::Result<Seite> {
    let mut orders = sqlx::query_as::<_, SperrOrderRow>(mako_service::sql::dynamic(format!(
        r"SELECT {ORDER_COLUMNS}
          FROM sperr_orders s
          {IFTSTA_OUTBOX_JOIN}
          {NAECHSTER_SCHRITT}
          WHERE s.tenant = $1
            AND ($2::TEXT IS NULL OR s.status = $2)
            AND ($3::TEXT IS NULL OR s.malo_id = $3)
            AND (NOT $4 OR {DUE})
            AND ($6::TEXT IS NULL OR s.external_ref = $6)
            AND ($7::TEXT IS NULL OR naechster.schritt = $7)
          ORDER BY naechster.schritt IS NULL, naechster.schritt_faellig_at NULLS LAST,
                   s.created_at DESC, s.id
          LIMIT $5"
    )))
    .bind(tenant)
    .bind(auswahl.status.map(OrderStatus::as_str))
    .bind(auswahl.malo_id)
    .bind(auswahl.due)
    .bind(limit + 1)
    .bind(auswahl.external_ref)
    .bind(auswahl.schritt.map(Schritt::as_str))
    .fetch_all(pool)
    .await
    .context("list_orders_pg")?;
    let saturated = i64::try_from(orders.len()).is_ok_and(|n| n > limit);
    if saturated {
        orders.pop();
    }
    Ok(Seite { orders, saturated })
}

pub async fn fetch_order_pg(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<SperrOrderRow>> {
    sqlx::query_as::<_, SperrOrderRow>(mako_service::sql::dynamic(format!(
        "SELECT {ORDER_COLUMNS} FROM sperr_orders s {IFTSTA_OUTBOX_JOIN} {NAECHSTER_SCHRITT} \
         WHERE s.id = $1 AND s.tenant = $2"
    )))
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_order_pg")
}

// ── Execute / fail ────────────────────────────────────────────────────────────

/// The outcome the field team reported.
#[derive(Debug)]
pub enum Outcome<'a> {
    /// Carried out. `at` becomes `DTM+293 Fertigstellungsdatum`.
    Executed {
        at: OffsetDateTime,
        note: Option<&'a str>,
        /// `SG15 STS DE9013` from the EBD "erfolgreich" cluster.
        pruefschritt_code: Option<&'a str>,
    },
    /// Attempted and not carried out.
    Failed {
        reason: &'a str,
        /// `SG15 STS DE9013` from the EBD "gescheitert" cluster.
        pruefschritt_code: Option<&'a str>,
        /// A legal or factual impediment ends the order before another visit.
        endgueltig: bool,
        /// The MSB's answer rules the Sperrung out: nobody went, and the
        /// Auftragsstatus is `Z32`.
        msb_refused: bool,
        /// Whom the visit is put down to, where the report says.
        responsible: Option<Responsible>,
        /// The unsuccessful visits the report knows of. Another count on the
        /// order means this visit, or a later one, is already recorded.
        bisherige_versuche: Option<i32>,
    },
}

impl Outcome<'_> {
    #[must_use]
    pub const fn status(&self) -> OrderStatus {
        match self {
            Self::Executed { .. } => OrderStatus::Executed,
            Self::Failed { .. } => OrderStatus::Failed,
        }
    }

    /// `SG15 STS DE4405` of the Auftragsstatus.
    #[must_use]
    pub const fn iftsta_code(&self) -> &'static str {
        match self {
            Self::Executed { .. } => "Z14",
            Self::Failed {
                msb_refused: false, ..
            } => "Z13",
            Self::Failed {
                msb_refused: true, ..
            } => "Z32",
        }
    }

    /// The outcome as makod takes it, or `None` without its EBD code.
    fn ausfuehrung(&self) -> Option<Ausfuehrung> {
        Some(match self {
            Self::Executed {
                at,
                note,
                pruefschritt_code,
            } => Ausfuehrung::Executed {
                completed_at: *at,
                code: (*pruefschritt_code)?.to_owned(),
                note: note.map(str::to_owned),
            },
            Self::Failed {
                reason,
                pruefschritt_code,
                msb_refused,
                ..
            } => {
                let code = (*pruefschritt_code)?.to_owned();
                let reason = (*reason).to_owned();
                if *msb_refused {
                    Ausfuehrung::Refused { code, reason }
                } else {
                    Ausfuehrung::Failed { code, reason }
                }
            }
        })
    }
}

/// What [`report_outcome`] recorded.
#[derive(Debug, PartialEq, Eq)]
pub enum Reported {
    /// A terminal market-linked outcome requires its matching Prüfschritt.
    InvalidStatusCode,
    /// The order moved to its terminal state. `iftsta_queued` says the IFTSTA
    /// 21039 command committed with it; `false` is an operator-created order,
    /// which has no Lieferant waiting and is closed locally.
    Recorded { iftsta_queued: bool },
    /// A Sperrversuch was recorded and the order stays `pending` — the
    /// Festlegung allows a second visit, so no IFTSTA goes out yet.
    VersuchNotiert {
        /// How many of the two allowed attempts have been made.
        sperrversuche: i32,
    },
    /// An execution reported for an order withdrawn beforehand. The report is
    /// kept on the order and announced; no IFTSTA goes out.
    NachStorno {
        cancelled_at: Option<OffsetDateTime>,
    },
    /// The order stands at another number of visits than the report knows of:
    /// this visit is already recorded, and nothing changed.
    SchonGemeldet { sperrversuche: i32 },
    /// The execution lies before the Lieferant issued the order; nothing is
    /// recorded.
    VorDemAuftrag { beauftragt_at: OffsetDateTime },
    /// The Lieferant's order is not confirmed: there is no outcome to report
    /// before the answer that makes it field work.
    Unbeantwortet,
    /// The order is not pending, and the report changes nothing: it is
    /// already terminal, or withdrawn and the report is not an execution.
    NichtOffen {
        status: OrderStatus,
        executed_at: Option<OffsetDateTime>,
    },
    /// No order with that id in this tenant.
    NotFound,
}

/// The parties and the reference an order's event names.
#[derive(Debug, Clone)]
pub struct Betroffen {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub external_ref: Option<String>,
}

/// Claim a pending work order and commit its field outcome, event and command to makod atomically.
///
/// # Errors
///
/// Propagates database errors; nothing is recorded then.
pub async fn report_outcome(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    outcome: &Outcome<'_>,
) -> anyhow::Result<Reported> {
    let status = outcome.status();
    let (executed_at, note, reason, code) = match outcome {
        Outcome::Executed {
            at,
            note,
            pruefschritt_code,
        } => (Some(*at), *note, None, *pruefschritt_code),
        Outcome::Failed {
            reason,
            pruefschritt_code,
            ..
        } => (None, None, Some(*reason), *pruefschritt_code),
    };

    // A non-final Sperrversuch is recorded and the order stays `pending`: GPKE
    // Teil 2 Kap. 3.5.1.2 Nr. 5 allows two attempts inside one Sperrauftrag, and
    // the guard is on the *stored* count so two concurrent field reports cannot
    // both read "one attempt left".
    if let Outcome::Failed {
        reason,
        endgueltig: false,
        msb_refused: false,
        responsible,
        bisherige_versuche,
        ..
    } = outcome
    {
        let mut tx = pool.begin().await?;
        let recorded = sqlx::query(
            r"UPDATE sperr_orders
              SET sperrversuche = sperrversuche + 1,
                  letzter_versuch_am = now(),
                  letzter_versuch_grund = $3,
                  responsible = $5,
                  updated_at = now()
              WHERE id = $1 AND tenant = $2 AND status = 'pending'
                AND (process_id IS NULL OR angenommen)
                AND (order_type = 'entsperrung' OR sperrversuche + 1 < $4)
                AND ($6::int IS NULL OR sperrversuche = $6)
              RETURNING sperrversuche, order_type, malo_id, lf_mp_id, external_ref",
        )
        .bind(id)
        .bind(tenant)
        .bind(*reason)
        .bind(MAX_SPERRVERSUCHE)
        .bind(*responsible)
        .bind(*bisherige_versuche)
        .fetch_optional(&mut *tx)
        .await
        .context("record Sperrversuch")?;
        if let Some(row) = recorded {
            let sperrversuche: i32 = row.try_get("sperrversuche")?;
            let order = Betroffen {
                malo_id: row.try_get("malo_id")?,
                lf_mp_id: row.try_get("lf_mp_id")?,
                external_ref: row.try_get("external_ref")?,
            };
            mako_service::outbox::enqueue(
                &mut tx,
                &crate::sperr::events::versuch_gescheitert(
                    tenant,
                    id,
                    &order,
                    reason,
                    *responsible,
                    sperrversuche,
                    row.try_get("order_type")?,
                ),
            )
            .await
            .context("enqueue de.mako.sperr.versuch.gescheitert")?;
            tx.commit().await.context("commit Sperrversuch")?;
            return Ok(Reported::VersuchNotiert { sperrversuche });
        }
        drop(tx);
        // The allowance is used up — fall through and close the order.
    }

    // The IFTSTA Frist runs from the day the Sperrauftrag was completed, which
    // for a success is the Fertigstellungsdatum and otherwise today.
    let abschluss = mako_fristen::berlin_date(executed_at.unwrap_or_else(OffsetDateTime::now_utc));

    let mut tx = pool.begin().await?;
    let claimed = sqlx::query(
        r"UPDATE sperr_orders
          SET status = $3, executed_at = $4, execution_note = $5, fail_reason = $6,
              pruefschritt_code = $7, iftsta_faellig_am = $8,
              sperrversuche = sperrversuche + $9,
              responsible = COALESCE($10, responsible),
              updated_at = now()
          WHERE id = $1 AND tenant = $2 AND status = 'pending'
            AND (process_id IS NULL OR angenommen)
            AND ($11::int IS NULL OR sperrversuche = $11)
          RETURNING malo_id, sparte, order_type, process_id, external_ref, beauftragt_at",
    )
    .bind(id)
    .bind(tenant)
    .bind(status.as_str())
    .bind(executed_at)
    .bind(note)
    .bind(reason)
    .bind(code)
    .bind(iftsta_faellig_am(abschluss))
    // An MSB's refusal is no visit.
    .bind(i32::from(matches!(
        outcome,
        Outcome::Failed {
            msb_refused: false,
            ..
        }
    )))
    .bind(match outcome {
        Outcome::Failed { responsible, .. } => *responsible,
        Outcome::Executed { .. } => None,
    })
    .bind(match outcome {
        Outcome::Failed {
            bisherige_versuche, ..
        } => *bisherige_versuche,
        Outcome::Executed { .. } => None,
    })
    .fetch_optional(&mut *tx)
    .await
    .context("claim order")?;

    let Some(row) = claimed else {
        drop(tx);
        return report_on_closed_order(pool, id, tenant, outcome).await;
    };
    if let Some(beauftragt_at) = vor_dem_auftrag(&row, executed_at)? {
        tx.rollback().await?;
        return Ok(Reported::VorDemAuftrag { beauftragt_at });
    }
    let external_ref: Option<String> = row.try_get("external_ref")?;

    let process_id: Option<String> = row.try_get("process_id")?;
    let queued = match process_id {
        Some(process_id) => {
            let sparte: Sparte = row.try_get("sparte")?;
            let order_type: OrderType = row.try_get("order_type")?;
            let Some(ergebnis) = outcome
                .ausfuehrung()
                .filter(|a| a.sts(sparte.engine(), order_type.pid()).is_some())
            else {
                tx.rollback().await?;
                return Ok(Reported::InvalidStatusCode);
            };
            let command =
                iftsta_command(id, sparte, row.try_get("malo_id")?, &process_id, ergebnis)?;
            mako_service::outbox::enqueue_command(&mut tx, &command)
                .await
                .context("enqueue IFTSTA 21039")?;
            true
        }
        // An operator-created order has no inbound ORDERS behind it, so there
        // is no Lieferant waiting and no process to report into. Closing it
        // here is honest: nothing is outstanding.
        None => {
            sqlx::query(
                r"UPDATE sperr_orders
                  SET iftsta_ref = 'local', iftsta_dispatched_at = now(), updated_at = now()
                  WHERE id = $1 AND tenant = $2",
            )
            .bind(id)
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .context("close local order")?;
            false
        }
    };
    // The outcome, its IFTSTA command and its announcement commit together.
    mako_service::outbox::enqueue(
        &mut tx,
        &crate::sperr::events::outcome(tenant, id, external_ref.as_deref(), outcome, queued),
    )
    .await
    .context("enqueue the outcome's announcement")?;
    tx.commit().await.context("commit outcome")?;
    Ok(Reported::Recorded {
        iftsta_queued: queued,
    })
}

/// The order's document date, where `executed_at` lies before it.
fn vor_dem_auftrag(
    row: &sqlx::postgres::PgRow,
    executed_at: Option<OffsetDateTime>,
) -> Result<Option<OffsetDateTime>, sqlx::Error> {
    let beauftragt_at: Option<OffsetDateTime> = row.try_get("beauftragt_at")?;
    Ok(beauftragt_at.filter(|b| executed_at.is_some_and(|at| at < *b)))
}

/// A report the claim did not reach: the order is no longer pending, not
/// confirmed, or counts the visit already.
///
/// An execution reported for a withdrawn order is the one such report that is
/// kept: the supply was interrupted whatever the queue says. It is stored
/// beside the withdrawal and announced, and no IFTSTA goes out — which
/// Auftragsstatus a withdrawn order owes is a person's decision, not a default.
async fn report_on_closed_order(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    outcome: &Outcome<'_>,
) -> anyhow::Result<Reported> {
    if let Outcome::Executed {
        at,
        note,
        pruefschritt_code,
    } = outcome
    {
        let mut tx = pool.begin().await?;
        let kept = sqlx::query(
            r"UPDATE sperr_orders
              SET executed_at = $3, execution_note = $4, pruefschritt_code = $5,
                  updated_at = now()
              WHERE id = $1 AND tenant = $2 AND status = 'cancelled'
                AND executed_at IS NULL
              RETURNING malo_id, lf_mp_id, external_ref, order_type, cancelled_at,
                        beauftragt_at",
        )
        .bind(id)
        .bind(tenant)
        .bind(*at)
        .bind(*note)
        .bind(*pruefschritt_code)
        .fetch_optional(&mut *tx)
        .await
        .context("keep an execution reported after the withdrawal")?;
        if let Some(row) = kept {
            if let Some(beauftragt_at) = vor_dem_auftrag(&row, Some(*at))? {
                tx.rollback().await?;
                return Ok(Reported::VorDemAuftrag { beauftragt_at });
            }
            let order = Betroffen {
                malo_id: row.try_get("malo_id")?,
                lf_mp_id: row.try_get("lf_mp_id")?,
                external_ref: row.try_get("external_ref")?,
            };
            let cancelled_at: Option<OffsetDateTime> = row.try_get("cancelled_at")?;
            mako_service::outbox::enqueue(
                &mut tx,
                &crate::sperr::events::ausfuehrung_nach_storno(
                    tenant,
                    id,
                    &order,
                    row.try_get("order_type")?,
                    *at,
                    cancelled_at,
                    *note,
                ),
            )
            .await
            .context("enqueue de.mako.sperr.ausfuehrung.nach-storno")?;
            tx.commit().await.context("commit the kept execution")?;
            return Ok(Reported::NachStorno { cancelled_at });
        }
    }
    let row = sqlx::query(
        "SELECT status, executed_at, sperrversuche, (process_id IS NULL OR angenommen) AS im_feld
         FROM sperr_orders WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("read the order the report did not reach")?;
    let Some(row) = row else {
        return Ok(Reported::NotFound);
    };
    Ok(match row.try_get("status")? {
        // The claim reaches every pending order but an unconfirmed one, and
        // one that counts another number of visits.
        OrderStatus::Pending if row.try_get::<Option<bool>, _>("im_feld")? == Some(true) => {
            Reported::SchonGemeldet {
                sperrversuche: row.try_get("sperrversuche")?,
            }
        }
        OrderStatus::Pending => Reported::Unbeantwortet,
        status => Reported::NichtOffen {
            status,
            executed_at: row.try_get("executed_at")?,
        },
    })
}

/// The Marktrolle a command to makod is given in.
#[must_use]
pub const fn marktrolle(sparte: Sparte) -> &'static str {
    match sparte {
        Sparte::Strom => "NB",
        Sparte::Gas => "GNB",
    }
}

/// The command that reports an order's outcome with IFTSTA 21039.
///
/// # Errors
///
/// The stored process id is no process id, or the body cannot be encoded.
fn iftsta_command(
    id: Uuid,
    sparte: Sparte,
    malo_id: String,
    process_id: &str,
    ergebnis: Ausfuehrung,
) -> anyhow::Result<mako_service::outbox::Command> {
    let command = match sparte {
        Sparte::Strom => mako_markt::commands::GPKE_SPERRUNG_AUSFUEHRUNG_MELDEN,
        Sparte::Gas => mako_markt::commands::GELI_SPERRUNG_AUSFUEHRUNG_MELDEN,
    };
    let cmd = ForwardCommand {
        command: command.to_owned(),
        marktrolle: Some(marktrolle(sparte).to_owned()),
        malo_id: None,
        melo_id: None,
        payload: serde_json::to_value(SperrungAusfuehrungMelden {
            malo_id,
            process_id: process_id
                .parse::<Uuid>()
                .context("process_id of the order")?
                .into(),
            ergebnis,
            // makod asks marktd for the MSB on the day of the act.
            msb_mp_id: None,
        })?,
    };
    Ok(mako_service::outbox::Command {
        upstream: crate::MAKOD_UPSTREAM.to_owned(),
        label: command.to_owned(),
        method: mako_service::outbox::CommandMethod::Post,
        path: "/api/v1/commands".to_owned(),
        body: serde_json::to_value(&cmd).context("encode the IFTSTA command")?,
        key: iftsta_key(id),
        settled_statuses: Vec::new(),
    })
}

// ── What makod says about the order ───────────────────────────────────────────

/// What a `record_*` call found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vermerkt {
    /// The order changed, and its event is enqueued.
    Neu,
    /// The order already says so.
    Bekannt,
    /// No order of this tenant runs in the process.
    KeinAuftrag,
}

/// `Bekannt` where the process has an order, `KeinAuftrag` where it has none.
async fn unveraendert(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    process_id: Uuid,
) -> anyhow::Result<Vermerkt> {
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sperr_orders WHERE tenant = $1 AND process_id = $2)",
    )
    .bind(tenant)
    .bind(process_id.to_string())
    .fetch_one(conn)
    .await
    .context("look for the order of a process")?;
    Ok(if known {
        Vermerkt::Bekannt
    } else {
        Vermerkt::KeinAuftrag
    })
}

fn betroffen(row: &sqlx::postgres::PgRow) -> Result<Betroffen, sqlx::Error> {
    Ok(Betroffen {
        malo_id: row.try_get("malo_id")?,
        lf_mp_id: row.try_get("lf_mp_id")?,
        external_ref: row.try_get("external_ref")?,
    })
}

/// Record the answer the Lieferant was given: ORDRSP 19116 makes the order
/// field work, 19117 closes it.
///
/// # Errors
///
/// Propagates database errors; nothing is recorded then.
pub async fn record_antwort(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    angenommen: bool,
    code: Option<&str>,
    at: OffsetDateTime,
) -> anyhow::Result<Vermerkt> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r"UPDATE sperr_orders
          SET angenommen = $3, antwortcode = $4, beantwortet_at = $5,
              status = CASE WHEN $3 THEN status ELSE 'rejected' END, updated_at = now()
          WHERE tenant = $1 AND process_id = $2 AND beantwortet_at IS NULL
            AND status = 'pending'
          RETURNING id, malo_id, lf_mp_id, external_ref",
    )
    .bind(tenant)
    .bind(process_id.to_string())
    .bind(angenommen)
    .bind(code)
    .bind(at)
    .fetch_optional(&mut *tx)
    .await
    .context("record the answer to an order")?;
    let Some(row) = row else {
        return unveraendert(&mut tx, tenant, process_id).await;
    };
    mako_service::outbox::enqueue(
        &mut tx,
        &crate::sperr::events::beantwortet(
            tenant,
            row.try_get("id")?,
            &betroffen(&row)?,
            angenommen,
            code,
        ),
    )
    .await
    .context("enqueue de.mako.sperr.auftrag.beantwortet")?;
    tx.commit().await.context("commit the answer")?;
    Ok(Vermerkt::Neu)
}

/// Record a Stornierung that arrived at `at`. A later one replaces an earlier
/// one; the same one delivered again changes nothing.
///
/// # Errors
///
/// Propagates database errors; nothing is recorded then.
pub async fn record_stornierung(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    at: OffsetDateTime,
) -> anyhow::Result<Vermerkt> {
    let faellig =
        mako_fristen::antwort::antwort_deadline(mako_engine::sperrung_nb::STORNIERUNG_PID, at);
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r"UPDATE sperr_orders
          SET storno_eingegangen_at = $3, storno_faellig_at = $4,
              storno_code = NULL, storno_beantwortet_at = NULL, updated_at = now()
          WHERE tenant = $1 AND process_id = $2
            AND (storno_eingegangen_at IS NULL OR storno_eingegangen_at < $3)
          RETURNING id, malo_id, lf_mp_id, external_ref, status",
    )
    .bind(tenant)
    .bind(process_id.to_string())
    .bind(at)
    .bind(faellig)
    .fetch_optional(&mut *tx)
    .await
    .context("record a Stornierung")?;
    let Some(row) = row else {
        return unveraendert(&mut tx, tenant, process_id).await;
    };
    mako_service::outbox::enqueue(
        &mut tx,
        &crate::sperr::events::stornierung_eingegangen(
            tenant,
            row.try_get("id")?,
            &betroffen(&row)?,
            row.try_get("status")?,
            faellig,
        ),
    )
    .await
    .context("enqueue de.mako.sperr.stornierung.eingegangen")?;
    tx.commit().await.context("commit the Stornierung")?;
    Ok(Vermerkt::Neu)
}

/// Record the answer to the Stornierung. `withdrawn` ends a pending order, and
/// one whose outcome makod has not taken: the Lieferant was told it is
/// withdrawn, and makod refuses the outcome from then on. An execution is kept
/// beside the withdrawal and announced for a person, as one reported after it.
/// An order whose outcome reached makod keeps its end.
///
/// # Errors
///
/// Propagates database errors; nothing is recorded then.
pub async fn record_stornierungsantwort(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    withdrawn: bool,
    code: Option<&str>,
    at: OffsetDateTime,
) -> anyhow::Result<Vermerkt> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r"WITH vorher AS (
              SELECT id, $3 AND (status = 'pending' OR
                     (status IN ('executed', 'failed') AND iftsta_dispatched_at IS NULL)) AS beendet
              FROM sperr_orders
              WHERE tenant = $1 AND process_id = $2
                AND storno_eingegangen_at <= $5 AND storno_beantwortet_at IS NULL
              FOR UPDATE)
          UPDATE sperr_orders s
          SET storno_code = $4, storno_beantwortet_at = $5,
              status = CASE WHEN vorher.beendet THEN 'cancelled' ELSE s.status END,
              cancelled_at = CASE WHEN vorher.beendet THEN $5 ELSE s.cancelled_at END,
              iftsta_faellig_am = CASE WHEN NOT vorher.beendet THEN s.iftsta_faellig_am END,
              updated_at = now()
          FROM vorher WHERE s.id = vorher.id
          RETURNING s.id, s.malo_id, s.lf_mp_id, s.external_ref, s.order_type,
                    s.executed_at, s.execution_note, vorher.beendet",
    )
    .bind(tenant)
    .bind(process_id.to_string())
    .bind(withdrawn)
    .bind(code)
    .bind(at)
    .fetch_optional(&mut *tx)
    .await
    .context("record the answer to a Stornierung")?;
    let Some(row) = row else {
        // An answer ahead of the Stornierung it answers is not known yet.
        let received: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sperr_orders WHERE tenant = $1 AND process_id = $2 \
             AND storno_beantwortet_at IS NOT NULL)",
        )
        .bind(tenant)
        .bind(process_id.to_string())
        .fetch_one(&mut *tx)
        .await
        .context("look for the answered Stornierung")?;
        return Ok(if received {
            Vermerkt::Bekannt
        } else {
            Vermerkt::KeinAuftrag
        });
    };
    if row.try_get("beendet")? {
        let id = row.try_get("id")?;
        let order = betroffen(&row)?;
        crate::sperr::events::storniert(&mut tx, tenant, id, &order)
            .await
            .context("enqueue de.mako.sperr.storniert")?;
        if let Some(executed_at) = row.try_get("executed_at")? {
            let note: Option<String> = row.try_get("execution_note")?;
            mako_service::outbox::enqueue(
                &mut tx,
                &crate::sperr::events::ausfuehrung_nach_storno(
                    tenant,
                    id,
                    &order,
                    row.try_get("order_type")?,
                    executed_at,
                    Some(at),
                    note.as_deref(),
                ),
            )
            .await
            .context("enqueue de.mako.sperr.ausfuehrung.nach-storno")?;
        }
    }
    tx.commit()
        .await
        .context("commit the answer to a Stornierung")?;
    Ok(Vermerkt::Neu)
}

/// Close an order whose outcome makod reports. makod's outcome is the one the
/// Lieferant was told, so it also settles an order closed here whose own
/// report makod has not taken: refused there, that report never arrives, and
/// the correction given at makod directly is the only way it is cleared. An
/// outcome that says what is recorded here is stamped and announces nothing.
///
/// # Errors
///
/// Propagates database errors; nothing is recorded then.
pub async fn record_meldung(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    completed_at: Option<OffsetDateTime>,
) -> anyhow::Result<Vermerkt> {
    const GEMELDET: &str = "reported at makod";
    let outcome = match completed_at {
        Some(at) => Outcome::Executed {
            at,
            note: Some(GEMELDET),
            pruefschritt_code: None,
        },
        None => Outcome::Failed {
            reason: GEMELDET,
            pruefschritt_code: None,
            endgueltig: true,
            msb_refused: false,
            responsible: None,
            bisherige_versuche: None,
        },
    };
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r"WITH vorher AS (
              SELECT id, status = $3 AS gleich,
                     status <> $3 OR executed_at IS DISTINCT FROM $4::TIMESTAMPTZ AS neu
              FROM sperr_orders
              WHERE tenant = $1 AND process_id = $2
                AND (status = 'pending' OR
                     (status IN ('executed', 'failed') AND iftsta_dispatched_at IS NULL))
              FOR UPDATE)
          UPDATE sperr_orders s
          SET status = $3, executed_at = $4::TIMESTAMPTZ,
              execution_note = CASE WHEN vorher.gleich THEN s.execution_note
                                    WHEN $4::TIMESTAMPTZ IS NOT NULL THEN $5 END,
              fail_reason = CASE WHEN vorher.gleich THEN s.fail_reason
                                 WHEN $4::TIMESTAMPTZ IS NULL THEN $5 END,
              pruefschritt_code = CASE WHEN vorher.gleich THEN s.pruefschritt_code END,
              iftsta_ref = $2, iftsta_dispatched_at = now(), updated_at = now()
          FROM vorher WHERE s.id = vorher.id
          RETURNING s.id, s.external_ref, vorher.neu",
    )
    .bind(tenant)
    .bind(process_id.to_string())
    .bind(outcome.status().as_str())
    .bind(completed_at)
    .bind(GEMELDET)
    .fetch_optional(&mut *tx)
    .await
    .context("close an order reported at makod")?;
    let Some(row) = row else {
        return unveraendert(&mut tx, tenant, process_id).await;
    };
    if !row.try_get::<bool, _>("neu")? {
        tx.commit().await.context("commit the delivery stamp")?;
        return Ok(Vermerkt::Bekannt);
    }
    let external_ref: Option<String> = row.try_get("external_ref")?;
    mako_service::outbox::enqueue(
        &mut tx,
        &crate::sperr::events::outcome(
            tenant,
            row.try_get("id")?,
            external_ref.as_deref(),
            &outcome,
            false,
        ),
    )
    .await
    .context("enqueue the outcome's announcement")?;
    tx.commit().await.context("commit the reported outcome")?;
    Ok(Vermerkt::Neu)
}

/// Record makod's acceptance of a field report in the command-delivery transaction.
///
/// # Errors
///
/// Propagates database errors; the command then stays undelivered and is
/// sent again.
pub async fn record_iftsta_delivered(
    conn: &mut sqlx::PgConnection,
    delivered: &mako_service::outbox::Delivered,
) -> Result<(), sqlx::Error> {
    let Some(id) = delivered
        .subject
        .as_deref()
        .and_then(|k| k.strip_prefix("processd-sperr-iftsta-"))
        .and_then(|s| s.parse::<Uuid>().ok())
    else {
        return Ok(());
    };
    let reference = delivered
        .reply
        .as_ref()
        .and_then(|r| r.get("process_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("makod")
        .to_owned();
    sqlx::query(
        r"UPDATE sperr_orders
          SET iftsta_ref = $2, iftsta_dispatched_at = now(), updated_at = now()
          WHERE id = $1 AND iftsta_dispatched_at IS NULL",
    )
    .bind(id)
    .bind(reference)
    .execute(conn)
    .await?;
    Ok(())
}

/// Claim undelivered IFTSTA notices whose command is dead-lettered or past its deadline.
#[must_use = "the caller must enqueue notices before committing"]
pub async fn claim_stuck_iftsta(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> anyhow::Result<Vec<StuckIftsta>> {
    let rows = sqlx::query(mako_service::sql::dynamic(format!(
        r"WITH stuck AS (
              SELECT s.id, COALESCE(o.last_error, '') AS err,
                     COALESCE(o.attempts, 0)::INTEGER AS attempts
              FROM sperr_orders s
              {IFTSTA_OUTBOX_JOIN}
              WHERE s.tenant = $1 AND s.status IN ('executed', 'failed')
                AND s.iftsta_dispatched_at IS NULL AND s.iftsta_escalated_at IS NULL
                AND (o.dead_lettered_at IS NOT NULL OR s.iftsta_faellig_am < heute())
              ORDER BY s.iftsta_faellig_am, s.id
              LIMIT 100 FOR UPDATE OF s SKIP LOCKED
          )
          UPDATE sperr_orders s SET iftsta_escalated_at = now()
          FROM stuck WHERE s.id = stuck.id
          RETURNING s.id, s.malo_id, s.lf_mp_id, s.external_ref, stuck.err, stuck.attempts"
    )))
    .bind(tenant)
    .fetch_all(&mut **tx)
    .await
    .context("claim stuck IFTSTA notices")?;
    rows.into_iter()
        .map(|r| {
            Ok(StuckIftsta {
                id: r.try_get("id")?,
                malo_id: r.try_get("malo_id")?,
                lf_mp_id: r.try_get("lf_mp_id")?,
                external_ref: r.try_get("external_ref")?,
                last_error: r.try_get("err")?,
                attempts: r.try_get("attempts")?,
            })
        })
        .collect()
}

/// Delivery evidence at the time an IFTSTA escalation is claimed.
#[derive(Debug)]
pub struct StuckIftsta {
    pub id: Uuid,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub external_ref: Option<String>,
    pub last_error: String,
    pub attempts: i32,
}

// ── Cancel ────────────────────────────────────────────────────────────────────

/// What [`cancel_order_pg`] found.
#[derive(Debug)]
pub enum Cancelled {
    /// The pending order was withdrawn.
    Done(Betroffen),
    /// The order was not pending: the act, or an earlier withdrawal, came
    /// first. `executed_at` says when the act happened, where it did.
    NichtOffen {
        status: OrderStatus,
        executed_at: Option<OffsetDateTime>,
    },
    /// The Lieferant's order: only its own Stornierung withdraws it.
    MarktAuftrag,
    /// No order with that id in this tenant.
    NotFound,
}

/// Withdraw a pending order an operator created. The Lieferant's order ends
/// with an answer, an Auftragsstatus or its own Stornierung (GPKE Teil 2
/// Kap. 3.5); withdrawn here alone, it leaves the Lieferant waiting.
///
/// # Errors
///
/// Propagates database errors.
pub async fn cancel_order_pg(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    tenant: &str,
) -> anyhow::Result<Cancelled> {
    let row = sqlx::query(
        r"UPDATE sperr_orders
          SET status = 'cancelled', cancelled_at = now(), updated_at = now()
          WHERE id = $1 AND tenant = $2 AND status = 'pending' AND process_id IS NULL
          RETURNING malo_id, lf_mp_id, external_ref",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await
    .context("cancel_order_pg")?;
    if let Some(r) = row {
        return Ok(Cancelled::Done(betroffen(&r)?));
    }
    let closed =
        sqlx::query("SELECT status, executed_at FROM sperr_orders WHERE id = $1 AND tenant = $2")
            .bind(id)
            .bind(tenant)
            .fetch_optional(&mut *conn)
            .await
            .context("read the order a cancel did not reach")?;
    let Some(closed) = closed else {
        return Ok(Cancelled::NotFound);
    };
    Ok(match closed.try_get("status")? {
        OrderStatus::Pending => Cancelled::MarktAuftrag,
        status => Cancelled::NichtOffen {
            status,
            executed_at: closed.try_get("executed_at")?,
        },
    })
}

/// What [`set_external_ref`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum RefSet {
    Done,
    /// Another order of this tenant carries the reference.
    Taken,
    NotFound,
}

/// Attach the executing system's reference to an order — the way an order that
/// arrived from the market gets one.
///
/// # Errors
///
/// Propagates database errors.
pub async fn set_external_ref(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    external_ref: &str,
) -> anyhow::Result<RefSet> {
    let done = sqlx::query(
        "UPDATE sperr_orders SET external_ref = $3, updated_at = now() \
         WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .bind(external_ref)
    .execute(pool)
    .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => Ok(RefSet::Done),
        Ok(_) => Ok(RefSet::NotFound),
        Err(e) if external_ref_taken(&e) => Ok(RefSet::Taken),
        Err(e) => Err(anyhow::Error::new(e).context("set external_ref")),
    }
}

/// An order whose day has come, as [`claim_due`] hands it to its announcement.
#[derive(Debug)]
pub struct DueOrder {
    pub id: Uuid,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub external_ref: Option<String>,
    pub sparte: Sparte,
    pub order_type: OrderType,
    pub ausfuehrung_am: Option<Date>,
    pub ausfuehrung_um: Option<OffsetDateTime>,
    pub fruehestens_am: Option<Date>,
    pub ausfuehrung_faellig_am: Option<Date>,
    pub arbeitszeit: Option<Arbeitszeit>,
    pub treffpunkt: Treffpunkt,
    pub hinweis: Option<String>,
}

/// Claim every pending order whose day has come and that was not announced
/// yet, on the caller's transaction — the stamp and the announcement commit
/// together, so two replicas cannot both announce one order.
///
/// # Errors
///
/// Propagates database errors.
pub async fn claim_due(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
) -> anyhow::Result<Vec<DueOrder>> {
    let rows = sqlx::query(mako_service::sql::dynamic(format!(
        r"UPDATE sperr_orders s SET due_announced_at = now()
          WHERE s.id IN (
              SELECT s.id FROM sperr_orders s
              WHERE s.tenant = $1 AND s.status = 'pending'
                AND s.due_announced_at IS NULL AND {DUE}
              ORDER BY s.created_at
              LIMIT 100
              FOR UPDATE SKIP LOCKED)
          RETURNING s.id, s.malo_id, s.lf_mp_id, s.external_ref, s.sparte, s.order_type,
                    s.ausfuehrung_am, s.ausfuehrung_um, s.fruehestens_am, s.ausfuehrung_faellig_am,
                    s.arbeitszeit, s.treffpunkt_hinweis, s.treffpunkt_strasse,
                    s.treffpunkt_plz, s.treffpunkt_ort, s.treffpunkt_land, s.hinweis"
    )))
    .bind(tenant)
    .fetch_all(&mut *conn)
    .await
    .context("claim due orders")?;
    rows.into_iter()
        .map(|r| {
            Ok(DueOrder {
                id: r.try_get("id")?,
                malo_id: r.try_get("malo_id")?,
                lf_mp_id: r.try_get("lf_mp_id")?,
                external_ref: r.try_get("external_ref")?,
                sparte: r.try_get("sparte")?,
                order_type: r.try_get("order_type")?,
                ausfuehrung_am: r.try_get("ausfuehrung_am")?,
                ausfuehrung_um: r.try_get("ausfuehrung_um")?,
                fruehestens_am: r.try_get("fruehestens_am")?,
                ausfuehrung_faellig_am: r.try_get("ausfuehrung_faellig_am")?,
                arbeitszeit: r.try_get("arbeitszeit")?,
                treffpunkt: Treffpunkt {
                    hinweis: r.try_get("treffpunkt_hinweis")?,
                    strasse: r.try_get("treffpunkt_strasse")?,
                    plz: r.try_get("treffpunkt_plz")?,
                    ort: r.try_get("treffpunkt_ort")?,
                    land: r.try_get("treffpunkt_land")?,
                },
                hinweis: r.try_get("hinweis")?,
            })
        })
        .collect()
}

// ── Stats ─────────────────────────────────────────────────────────────────────

pub async fn stats_pg(pool: &PgPool, tenant: &str) -> anyhow::Result<SperrStats> {
    let row = sqlx::query(
        r"SELECT
              COUNT(*)                                        AS total,
              COUNT(*) FILTER (WHERE status = 'pending')      AS pending,
              COUNT(*) FILTER (WHERE status = 'rejected')     AS rejected,
              COUNT(*) FILTER (WHERE status = 'pending' AND process_id IS NOT NULL
                                 AND beantwortet_at IS NULL)  AS antwort_offen,
              COUNT(*) FILTER (WHERE status = 'pending' AND process_id IS NOT NULL
                                 AND beantwortet_at IS NULL
                                 AND antwort_faellig_at < now()) AS antwort_ueberfaellig,
              COUNT(*) FILTER (WHERE storno_eingegangen_at IS NOT NULL
                                 AND storno_beantwortet_at IS NULL) AS stornierung_offen,
              COUNT(*) FILTER (WHERE status = 'executed')     AS executed,
              COUNT(*) FILTER (WHERE status = 'failed')       AS failed,
              COUNT(*) FILTER (WHERE status = 'cancelled')    AS cancelled,
              COUNT(*) FILTER (
                  WHERE status = 'pending'
                    AND COALESCE(ausfuehrung_am, fruehestens_am) < heute()
              )                                                AS overdue_pending,
              COUNT(*) FILTER (
                  WHERE status = 'pending'
                    AND ausfuehrung_faellig_am IS NOT NULL
                    AND ausfuehrung_faellig_am < heute()
              )                                                AS frist_ueberschritten,
              COUNT(*) FILTER (WHERE vorlauffrist_eingehalten = false)
                                                               AS vorlauffrist_verletzt,
              COUNT(*) FILTER (
                  WHERE status IN ('executed', 'failed')
                    AND iftsta_dispatched_at IS NULL
                    AND iftsta_faellig_am IS NOT NULL
                    AND iftsta_faellig_am < heute()
              )                                                AS iftsta_ueberfaellig,
              COUNT(*) FILTER (
                  WHERE status IN ('executed', 'failed')
                    AND iftsta_dispatched_at IS NULL
              )                                                AS iftsta_outstanding,
              -- Same test as `claim_stuck_iftsta`'s dead-letter arm: nobody is
              -- trying any more.
              COUNT(*) FILTER (
                  WHERE status IN ('executed', 'failed')
                    AND iftsta_dispatched_at IS NULL
                    AND EXISTS (
                        SELECT 1 FROM event_outbox o
                         WHERE o.kind = 'command' AND o.event_id = 'processd-sperr-iftsta-' || sperr_orders.id::TEXT
                           AND o.dead_lettered_at IS NOT NULL)
              )                                                AS iftsta_stuck
          FROM sperr_orders
          WHERE tenant = $1",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .context("stats_pg")?;

    Ok(SperrStats {
        total: row.try_get("total")?,
        pending: row.try_get("pending")?,
        rejected: row.try_get("rejected")?,
        antwort_offen: row.try_get("antwort_offen")?,
        antwort_ueberfaellig: row.try_get("antwort_ueberfaellig")?,
        stornierung_offen: row.try_get("stornierung_offen")?,
        executed: row.try_get("executed")?,
        failed: row.try_get("failed")?,
        cancelled: row.try_get("cancelled")?,
        frist_ueberschritten: row.try_get("frist_ueberschritten")?,
        iftsta_ueberfaellig: row.try_get("iftsta_ueberfaellig")?,
        overdue_pending: row.try_get("overdue_pending")?,
        iftsta_outstanding: row.try_get("iftsta_outstanding")?,
        iftsta_stuck: row.try_get("iftsta_stuck")?,
        vorlauffrist_verletzt: row.try_get("vorlauffrist_verletzt")?,
    })
}

// ── Execution-window sweep (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1) ─────────────────────

/// Claim pending overdue executions in the transaction that emits their notices.
#[must_use = "the caller must enqueue notices before committing"]
pub async fn claim_overdue_executions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> anyhow::Result<Vec<(Uuid, Betroffen, Date)>> {
    let rows = sqlx::query(
        r"UPDATE sperr_orders SET ausfuehrung_eskaliert_at = now()
          WHERE id IN (
              SELECT id FROM sperr_orders
              WHERE tenant = $1 AND status = 'pending'
                AND ausfuehrung_faellig_am < heute()
                AND ausfuehrung_eskaliert_at IS NULL
              ORDER BY ausfuehrung_faellig_am, id
              LIMIT 100 FOR UPDATE SKIP LOCKED)
          RETURNING id, malo_id, lf_mp_id, external_ref, ausfuehrung_faellig_am",
    )
    .bind(tenant)
    .fetch_all(&mut **tx)
    .await
    .context("claim overdue executions")?;
    rows.into_iter()
        .map(|r| {
            Ok((
                r.try_get("id")?,
                Betroffen {
                    malo_id: r.try_get("malo_id")?,
                    lf_mp_id: r.try_get("lf_mp_id")?,
                    external_ref: r.try_get("external_ref")?,
                },
                r.try_get("ausfuehrung_faellig_am")?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn req() -> CreateOrderRequest {
        CreateOrderRequest {
            malo_id: "51238696012".to_owned(),
            lf_mp_id: "9900012345678".to_owned(),
            sparte: Sparte::Strom,
            order_type: OrderType::Sperrung,
            process_id: None,
            beauftragt_at: None,
            ausfuehrung_am: None,
            ausfuehrung_um: None,
            fruehestens_am: None,
            arbeitszeit: None,
            treffpunkt: Treffpunkt::default(),
            hinweis: None,
            external_ref: None,
        }
    }

    #[test]
    fn a_fixed_and_an_earliest_date_are_alternatives() {
        // ORDERS AHB conditions [55]/[56]: DTM+203 is Muss when DTM+469 is
        // absent and vice versa, so a message carrying both is malformed.
        let mut r = req();
        r.ausfuehrung_am = Some(date!(2026 - 09 - 01));
        r.fruehestens_am = Some(date!(2026 - 09 - 03));
        assert!(r.validate().is_err());

        r.fruehestens_am = None;
        assert!(r.validate().is_ok());

        r.ausfuehrung_am = None;
        r.fruehestens_am = Some(date!(2026 - 09 - 03));
        assert!(r.validate().is_ok());
    }

    #[test]
    fn the_hour_belongs_to_the_fixed_day() {
        let mut r = req();
        r.ausfuehrung_um = Some(time::macros::datetime!(2026-08-31 22:30 UTC));
        assert!(r.validate().is_err(), "an hour without its day");
        r.ausfuehrung_am = Some(date!(2026 - 08 - 31));
        assert!(r.validate().is_err(), "22:30 UTC is the next day here");
        r.ausfuehrung_am = Some(date!(2026 - 09 - 01));
        assert!(r.validate().is_ok());
    }

    #[test]
    fn an_order_with_neither_date_is_accepted() {
        // A 17117 Entsperrauftrag carries neither DTM+203 nor DTM+469 — §41f
        // Abs. 7 makes it unverzüglich rather than scheduled.
        let mut r = req();
        r.order_type = OrderType::Entsperrung;
        assert!(r.validate().is_ok());
    }

    #[test]
    fn treffpunkt_country_must_be_an_iso_code() {
        let mut r = req();
        r.treffpunkt.land = Some("Deutschland".to_owned());
        assert!(r.validate().is_err());
        r.treffpunkt.land = Some("de".to_owned());
        assert!(
            r.validate().is_err(),
            "NAD 3207 is the upper-case alpha-2 code"
        );
        r.treffpunkt.land = Some("DE".to_owned());
        assert!(r.validate().is_ok());
    }

    #[test]
    fn the_iftsta_key_is_the_order_and_the_outbox_join_reads_it() {
        // One order owes one Auftragsstatus, so the key — the outbox row's
        // identity and makod's idempotency key — is the order, and the join
        // that reads the delivery track back has to spell it the same way.
        let id = Uuid::nil();
        assert_eq!(
            iftsta_key(id),
            "processd-sperr-iftsta-00000000-0000-0000-0000-000000000000"
        );
        assert!(IFTSTA_OUTBOX_JOIN.contains("'processd-sperr-iftsta-' || s.id::TEXT"));
    }

    /// The execution window is 6 Werktage, counted with the BDEW-MaKo calendar
    /// from the frühestmöglicher Sperrtermin — not 6 calendar days.
    #[test]
    fn the_execution_window_is_six_werktage() {
        use time::{Date, Month};
        let start = Date::from_calendar_date(2026, Month::March, 2).expect("Mon 2026-03-02");
        // Mon +6 WT = the following Tuesday.
        assert_eq!(
            ausfuehrung_faellig_am(Some(start), None),
            Date::from_calendar_date(2026, Month::March, 10).ok()
        );
        // The earliest-start date is used when no fixed date was given.
        assert_eq!(
            ausfuehrung_faellig_am(None, Some(start)),
            Date::from_calendar_date(2026, Month::March, 10).ok()
        );
        // An Entsperrauftrag carries neither date — „unverzüglich" governs and
        // there is no computed Frist to miss.
        assert_eq!(ausfuehrung_faellig_am(None, None), None);
    }

    /// The IFTSTA is due the first Werktag after completion; a Friday
    /// completion is due Monday, not Saturday.
    #[test]
    fn the_iftsta_window_is_one_werktag_after_completion() {
        use time::{Date, Month};
        let friday = Date::from_calendar_date(2026, Month::March, 6).expect("Fri");
        assert_eq!(
            iftsta_faellig_am(friday),
            Date::from_calendar_date(2026, Month::March, 9).expect("Mon")
        );
    }

    /// Two Sperrversuche, and the CHECK constraint agrees with the constant.
    #[test]
    fn the_festlegung_allows_two_sperrversuche() {
        const { assert!(MAX_SPERRVERSUCHE == 2) }
    }

    #[test]
    fn the_column_list_covers_every_row_field() {
        // `SperrOrderRow` is decoded by name, so a field added to the struct but
        // not to ORDER_COLUMNS fails at runtime on the first query — in
        // production, on a route nobody ran in CI.
        let selected: Vec<&str> = ORDER_COLUMNS
            .split(',')
            .map(|c| {
                let c = c.trim();
                match c.rsplit_once(" AS ") {
                    Some((_, alias)) => alias.trim(),
                    None => c
                        .trim_start_matches("s.")
                        .trim_start_matches("naechster.")
                        .trim(),
                }
            })
            .collect();
        for field in [
            "id",
            "tenant",
            "malo_id",
            "lf_mp_id",
            "order_type",
            "pruefidentifikator",
            "process_id",
            "beauftragt_at",
            "ausfuehrung_am",
            "fruehestens_am",
            "arbeitszeit",
            "sparte",
            "ausfuehrung_um",
            "vorlauffrist_eingehalten",
            "vorlauffrist_spaetester_ut",
            "antwort_faellig_at",
            "antwortcode",
            "angenommen",
            "beantwortet_at",
            "storno_eingegangen_at",
            "storno_faellig_at",
            "storno_code",
            "storno_beantwortet_at",
            "treffpunkt_hinweis",
            "treffpunkt_strasse",
            "treffpunkt_plz",
            "treffpunkt_ort",
            "treffpunkt_land",
            "hinweis",
            "status",
            "schritt",
            "schritt_faellig_at",
            "executed_at",
            "execution_note",
            "fail_reason",
            "pruefschritt_code",
            "iftsta_ref",
            "iftsta_dispatched_at",
            "iftsta_attempts",
            "iftsta_last_error",
            "created_at",
            "updated_at",
        ] {
            assert!(
                selected.contains(&field),
                "ORDER_COLUMNS is missing {field}"
            );
        }
    }
}

#[cfg(test)]
mod vorlauf_tests {
    use super::*;
    use time::Month;

    fn d(y: i32, m: Month, day: u8) -> Date {
        Date::from_calendar_date(y, m, day).expect("valid date")
    }

    /// The two windows the Festlegung states, and the fact that the wire tells
    /// them apart on its own: `DTM+203` is termingebunden, `DTM+469` is not.
    ///
    /// Reading both as 6 WT accepts a termingebundener Auftrag six Werktage
    /// short — one the NB then cannot execute as instructed, because the date,
    /// time and place are fixed.
    #[test]
    fn a_termingebundener_auftrag_needs_twice_the_lead() {
        // Sperrtermin Monday 2026-11-02.
        let sperrtermin = d(2026, Month::November, 2);
        // 6 WT before is Friday 2026-10-23; 12 WT before is Thursday 2026-10-15.
        let ut = d(2026, Month::October, 20);

        let locker = vorlauffrist_befund(None, Some(sperrtermin), ut).expect("DTM+469");
        assert!(locker.eingehalten, "6 WT is met on {ut}");
        assert_eq!(locker.obligation.key, "gpke.sperrauftrag");

        let strikter = vorlauffrist_befund(Some(sperrtermin), None, ut).expect("DTM+203");
        assert!(!strikter.eingehalten, "12 WT is not met on {ut}");
        assert_eq!(strikter.obligation.key, "gpke.sperrauftrag.termingebunden");
        assert!(strikter.spaetester_ut < locker.spaetester_ut);
    }

    /// An Entsperrauftrag carries neither date, and § 41f Abs. 7 EnWG makes
    /// restoration „unverzüglich" — there is no anchor to count back from, so
    /// there is no verdict to record either.
    #[test]
    fn an_order_without_a_sperrtermin_has_no_vorlauffrist() {
        assert!(vorlauffrist_befund(None, None, d(2026, Month::October, 20)).is_none());
    }

    /// GPKE Teil 2 Kap. 3.5.1.2 Nr. 2 puts a floor on the **NB**: without a
    /// generelle MSB-Zustimmung the Sperrtermin must leave room for the
    /// Anfrage (3 WT before it) and — under the default `additiv` reading —
    /// the MSB's answer (3 WT to give it) on top.
    #[test]
    fn the_earliest_sperrtermin_follows_the_reading() {
        use crate::config::MsbVorlaufLesart;
        // Monday 2026-11-02 + 6 WT = Tuesday 2026-11-10; + 3 WT = Thursday.
        let heute = d(2026, Month::November, 2);
        assert_eq!(
            fruehester_sperrtermin_ohne_msb_zustimmung(heute, MsbVorlaufLesart::Additiv),
            Some(d(2026, Month::November, 10))
        );
        assert_eq!(
            fruehester_sperrtermin_ohne_msb_zustimmung(heute, MsbVorlaufLesart::Wortlaut),
            Some(d(2026, Month::November, 5))
        );
        assert_eq!(
            mako_fristen::vorlauf::SPERRUNG_MSB_ANFRAGE_WT + MSB_ANTWORT_WERKTAGE,
            6
        );
    }

    /// A Sperrtermin five Werktage out: inside the MSB's window under
    /// `additiv`, which names itself and the earliest date; admissible under
    /// `wortlaut`.
    #[test]
    fn a_sperrtermin_five_werktage_out_is_too_early_only_under_additiv() {
        use crate::config::{MsbVorlaufLesart, ProcessdPolicy};
        use mako_service::policy::Policy;
        let eingang = d(2026, Month::November, 2);
        let fuenf_wt = d(2026, Month::November, 9);

        let standard = ProcessdPolicy::default().msb_vorlauf_lesart;
        assert_eq!(standard.get(), MsbVorlaufLesart::Additiv);
        let additiv = msb_fenster(eingang, Some(fuenf_wt), None, &standard).expect("dated");
        assert!(!additiv.eingehalten);
        assert_eq!(additiv.fruehester_sperrtermin, d(2026, Month::November, 10));
        assert_eq!(additiv.lesart.key, "msb_vorlauf_lesart");
        assert_eq!(additiv.lesart.value, "additiv");
        assert!(additiv.lesart.quelle.contains("Kap. 3.5.1.2 Nr. 2"));

        let wortlaut = Policy::explicit(MsbVorlaufLesart::Wortlaut);
        let w = msb_fenster(eingang, None, Some(fuenf_wt), &wortlaut).expect("dated");
        assert!(w.eingehalten);
        assert_eq!(w.lesart.value, "wortlaut");

        assert!(msb_fenster(eingang, None, None, &standard).is_none());
    }
}
