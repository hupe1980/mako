//! PostgreSQL persistence for `einsd`.
//!
//! Settlement formulas are implemented in the [`eeg-billing`] crate.
//! This module is responsible for:
//! - Plant registration and lifecycle (CRUD on `eeg_anlagen`)
//! - Persisting settlement receipts (`settlement_receipts`)
//! - KWKG hour-limit state tracking (`kwk_strom_kwh_gesamt` column)
//! - EPEX monthly price storage
//!
//! [`eeg-billing`]: eeg_billing

use crate::models::{
    AUSFALLVERGUETUNG, KWKG_ZUSCHLAG, MIETERSTROM, UNENTGELTLICHE_ABNAHME, VERGUETUNG,
};
use anyhow::Context as _;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

// ── EEG/KWKG Anlage ──────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/anlagen` and `PUT /api/v1/anlagen/{tr_id}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnlageUpsertRequest {
    pub tr_id: String,
    pub malo_id: String,
    /// Qualified feed-in contract reference, when the plant is settled under a contract.
    pub feed_in_contract: Option<String>,
    pub melo_id: Option<String>,
    /// EEG law year of commissioning (2000/2004/2009/2012/2017/2021/2023) or `0` for KWKG.
    pub eeg_gesetz: i16,
    /// ISO 8601 commissioning date (Inbetriebnahmedatum).
    pub inbetriebnahme: String,
    /// Installed peak power in kWp (or kW_el for KWKG).
    pub leistung_kwp: Decimal,
    /// Generator type — see schema CHECK constraint for all valid values.
    pub erzeugungsart: String,
    /// EEG feed-in tariff / KWKG KWK-Zuschlag rate in ct/kWh.
    pub verguetungssatz_ct: Decimal,
    /// Which §48 rate column the plant is paid from: `"UEBERSCHUSS"` (default),
    /// `"VOLLEINSPEISUNG"` (§48 Abs. 2a bonus) or `"KWK_ZUSCHLAG"` (KWKG).
    #[serde(default = "default_ueberschuss")]
    pub verguetungsform: String,
    /// Settlement model. Omitted, `[policy] sect21c_ohne_zuordnung` decides.
    #[serde(default)]
    pub settlement_model: String,
    pub direktvermarktung: Option<bool>,
    /// Anzulegender Wert ct/kWh (Direktvermarktung / Ausschreibungswert).
    pub direktverm_aw_ct: Option<Decimal>,
    /// Direktvermarkter MP-ID.
    pub direktverm_mp_id: Option<String>,
    /// §21 Abs. 3 EEG Mieterstrom surcharge ct/kWh.
    pub mieter_zuschlag_ct: Option<Decimal>,
    /// BNetzA Zuschlag-ID for Ausschreibungsanlagen.
    pub ausschreibungs_zuschlag_id: Option<String>,
    /// §22 EEG 2023 — awarded anzulegender Wert (ct/kWh) from the BNetzA tender.
    #[serde(default)]
    pub zuschlagswert_ct: Option<Decimal>,
    /// Date of the BNetzA award notification (`CCYY-MM-DD`).
    #[serde(default)]
    pub zuschlag_datum: Option<String>,
    /// Date of the awarded tender round (YYYY-MM-DD), required for EEG tender settlement and for registering tendered onshore wind. For tendered onshore wind it must not lie after `zuschlag_datum`.
    #[serde(default)]
    pub gebotstermin: Option<String>,
    /// §39n EEG 2023 — Innovationsausschreibung (fixed market premium).
    #[serde(default)]
    pub ist_innovationsausschreibung: Option<bool>,
    /// §22b EEG 2023 — Bürgerenergiegesellschaft (§3 Nr. 15).
    #[serde(default)]
    pub ist_buergerenergie: Option<bool>,
    // ── Repowering (§3 Nr. 30 i.V.m. §25 EEG 2023) ──────────────────────────
    /// `true` for a Vollrepowering — replacing the generator unit. It is a fresh
    /// Inbetriebnahme (§3 Nr. 30), so §25 restarts from `repowering_datum` and the
    /// §51 regime is re-derived from that date.
    pub ist_repowering: Option<bool>,
    /// Original commissioning date before repowering (for audit trail).
    pub ursprungs_inbetriebnahme: Option<String>,
    /// Date of repowering — new `inbetriebnahme` for Förderungsdauer calculation.
    pub repowering_datum: Option<String>,
    // ── Zusammenlegung (§24 EEG 2023) ───────────────────────────────────────
    /// For merged plants: TR-ID of the parent entity.
    pub parent_tr_id: Option<String>,
    // ── KWKG §§ 7, 8 ─────────────────────────────────────────────────────────
    /// § 6 Abs. 1 KWKG — which class the plant belongs to:
    /// `"NEU" | "MODERNISIERT" | "NACHGERUESTET"`.
    ///
    /// It decides the § 7 Abs. 1 Nr. 5 rate above 2 MW and the § 8 Förderdauer.
    pub kwk_anlagenart: Option<String>,
    /// § 7 KWKG — what the KWK-Strom is used for:
    /// `"NETZ_DER_ALLGEMEINEN_VERSORGUNG"` for Abs. 1, or one of
    /// `"NICHT_EINGESPEIST_BIS100KW" | "NICHT_EINGESPEIST_KUNDENANLAGE" |
    /// "NICHT_EINGESPEIST_STROMKOSTENINTENSIV" |
    /// "NICHT_EINGESPEIST_BRANCHE_ANLAGE2"` for the § 7 Abs. 2/3 ladders, which
    /// pay markedly less.
    pub kwk_verwendung: Option<String>,
    /// § 7 Abs. 1 Satz 2 KWKG — whether the Bundesministerium für Wirtschaft und
    /// Energie published its Angemessenheits-Feststellung in the Bundesanzeiger.
    ///
    /// The 0,5 ct uplift on Nr. 5 lit. a is payable „soweit" it did, so this
    /// defaults to `false` and the uplift is not paid until an operator records
    /// the publication.
    pub kwk_bmwk_feststellung: Option<bool>,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c aa KWKG — day the BImSchG-Genehmigung was
    /// erteilt (ISO 8601). Keeps the claim of a plant in Dauerbetrieb after
    /// 31.12.2026 when dated by then and the plant runs within four years of it.
    pub kwk_bimschg_genehmigung: Option<String>,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c bb KWKG — day of the verbindliche
    /// Bestellung (ISO 8601), where no BImSchG-Genehmigung is required. Not
    /// together with `kwk_bimschg_genehmigung`.
    pub kwk_verbindliche_bestellung: Option<String>,
    /// § 8 Abs. 2/3 KWKG — the cost of the Modernisierung or Nachrüstung as a
    /// share of the cost of building the plant new (`0.25` = 25 %).
    ///
    /// It selects the Vollbenutzungsstunden for a modernisierte or nachgerüstete
    /// plant; a neue Anlage does not need it (§ 8 Abs. 1 is a flat 30 000 h).
    pub kwk_kostenanteil: Option<rust_decimal::Decimal>,
    /// § 8 Abs. 2 KWKG — whole years between the plant first taking up
    /// Dauerbetrieb and this Modernisierung.
    ///
    /// Each Nummer of Abs. 2 has its own Karenzzeit (2, 5 and 10 years), so a
    /// Modernisierung inside it buys no Förderdauer however much it cost.
    pub kwk_jahre_seit_dauerbetrieb: Option<u32>,
    /// § 8 Abs. 2 Nr. 1 lit. c KWKG — whether the plant is a
    /// Dampfsammelschienen-KWK-Anlage with more than 50 MW electrical capacity,
    /// which is the only kind the 6 000-hour tier is open to.
    pub kwk_ist_dampfsammelschiene_ueber_50_mw: Option<bool>,
    /// § 8 Abs. 1–3 KWKG — Förderdauer in Vollbenutzungsstunden.
    ///
    /// Derived from `kwk_anlagenart` and `kwk_kostenanteil` when omitted.
    pub kwk_foerderdauer_h: Option<i32>,
    // ── Flexibilitätsprämie (§50 EEG) ───────────────────────────────────────
    /// Registered flex capacity in kW (§50 EEG biomass flex premium).
    pub flex_leistung_kw: Option<Decimal>,
    /// Flexibilitätsprämie rate in ct/kWh.
    pub flex_praemie_ct_kwh: Option<Decimal>, // ── MaStR + Bankverbindung ────────────────────────────────────────────────────────────────
    /// Whether the plant is registered in the Marktstammdatenregister (MaStR).
    ///
    /// When `false`: §52 penalty applies until registration is confirmed.
    /// - EEG 2023 plants: €10/kW/month Pflichtzahlung (§52 Abs. 1 Nr. 11 EEG 2023)
    /// - EEG ≤2021 plants: Vergütung = 0 (old §52/§47 via §100 Übergangsregelung)
    ///
    /// Confirm via `POST /api/v1/anlagen/{tr_id}/mastr-registrierung`.
    #[serde(default = "default_mastr_true")]
    pub mastr_registriert: bool,
    /// MaStR Registrierungsnummer (e.g. `"SEE900000000001"`).
    pub mastr_nummer: Option<String>,
    /// Date of MaStR registration (ISO 8601).
    pub mastr_datum: Option<String>,
    /// The operator. Payout account and § 19 UStG election live on the
    /// `einspeiser` record, because both belong to the person and not to the
    /// installation — see [`crate::pg_einspeiser`].
    ///
    /// **Mandatory.** § 7 Abs. 1 EEG 2023 puts the payment on the
    /// Netzbetreiber, and a plant nobody can be paid for is not a plant this
    /// service can act on — so `eeg_anlagen.einspeiser_id` is `NOT NULL`
    /// behind `fk_anlage_einspeiser`, and [`upsert_anlage`] refuses an id that
    /// names no registered Anlagenbetreiber. Register the operator first
    /// (`PUT /api/v1/einspeiser/{einspeiser_id}`).
    pub einspeiser_id: String,
    pub notes: Option<String>,
    /// § 9 Abs. 2 EEG — the plant carries a technische Einrichtung with which
    /// the Netzbetreiber can reduce the Einspeiseleistung remotely (Satz 1
    /// Nr. 1 resp. Nr. 2 lit. a).
    ///
    /// Defaults to `false`, which is a § 52 Abs. 1 Nr. 1 breach wherever § 9
    /// asks for it — so a compliant plant has to say so.
    #[serde(default)]
    pub sect9_fernsteuerbarkeit: bool,
    /// § 9 Abs. 2 EEG — the maximale Wirkleistungseinspeisung is limited to 60 %
    /// of the installed capacity at the Verknüpfungspunkt (Satz 1 Nr. 2 lit. b
    /// resp. Nr. 3). Cumulative with the Fernsteuerbarkeit in the Nr. 2 band,
    /// not an alternative to it.
    #[serde(default)]
    pub sect9_begrenzung_60: bool,
    /// Wechselrichterleistung in Voltampere — the second half of the § 9 Abs. 2
    /// Satz 4 Steckersolar carve-out. Absent leaves the carve-out shut.
    pub wechselrichterleistung_va: Option<Decimal>,
    /// §9 EEG — date the Fernsteuerbarkeit was installed (ISO 8601).
    pub fernsteuerbarkeit_datum: Option<String>,
    /// § 51b EEG 2023 tender for biogas excluding biomethane. Each delivery
    /// interval at or below 2 ct/kWh has zero anzulegender Wert.
    #[serde(default)]
    pub is_biogas_sect51b: bool,
    /// Registered pilot designation for negative-price settlement.
    #[serde(default)]
    pub pilot_wind_basis: Option<String>,
    /// §100 EEG — the date the operator declared, in Textform, that §§51 and 51a
    /// shall apply to this Bestandsanlage (ISO 8601).
    ///
    /// The declaration takes effect at the earliest at the end of the calendar
    /// year in which the plant is fitted with an iMSys, so it needs
    /// `imesys_rollout_datum` to start running. From the effective date the plant
    /// is settled under the Solarspitzengesetz §51 regime and its anzulegender
    /// Wert rises by 0,6 ct/kWh.
    pub sect51_optin_erklaert_am: Option<String>,
    /// § 3 Nr. 36b EEG — the day the operator declared to the Netzbetreiber
    /// that the plant runs as a Nulleinspeiseanlage (ISO 8601). From
    /// 01.01.2027 § 52 Abs. 1 Nr. 1 and 9 then charge nothing (§ 100 Abs. 10
    /// EEG).
    #[serde(default)]
    pub nulleinspeisung_erklaert_am: Option<String>,
    /// The first day the plant no longer runs as one (ISO 8601).
    #[serde(default)]
    pub nulleinspeisung_beendet_am: Option<String>,
    /// § 100 Abs. 7 EEG 2023 — whether the plant had a claim to the
    /// Einspeisevergütung on 31.12.2020. `POST_EEG_SPOT` requires `true`.
    #[serde(default)]
    pub verguetungsanspruch_ende_2020: Option<bool>,
    /// §36e / §37e / §39e EEG 2023 — the date the BNetzA Zuschlag lapses if the
    /// plant is not commissioned in time (ISO 8601). From that date the plant has
    /// no award to settle against.
    pub zuschlag_erloeschen_datum: Option<String>,

    // ── §§42–44 EEG 2023 — Biomass fuel composition ──────────
    /// Primary fuel type fed into the plant.
    ///
    /// Matches [`eeg_billing::biomasse::BiomassBrennstoff`] DB variants:
    /// `PFLANZLICHE_BIOMASSE | BIOMETHAN_AUS_BIOMASSE | GUELLE | FESTMIST |
    /// HOLZBIOMASSE | KLAERGAS | DEPONIEGAS | GRUBENGAS | BIOABFALL`
    ///
    /// `None` for non-biomass plants (solar, wind, KWKG, hydro …).
    /// When set, the settlement engine enforces the § 39i Abs. 1 Getreide- und
    /// Mais-Höchstanteil and detects § 44 Güllekleinanlage eligibility at every
    /// billing period.
    pub biomasse_hauptbrennstoff: Option<String>,

    /// §44 EEG 2023 — fraction of energy input from liquid/solid manure (0.0–1.0).
    ///
    /// When `biomasse_guelle_anteil ≥ 0.80` **and** `leistung_kwp ≤ 150 kW`
    /// (§ 44 Abs. 2 Nr. 2: installierte Leistung „höchstens 150 Kilowatt"),
    /// the plant qualifies as a **Güllekleinanlage** and receives the higher
    /// §44 rate — 75 kW is only the Abs. 1 Nr. 1 Bemessungsleistung band.
    /// Use [`eeg_billing::rates::guelle_lookup`] to look up the applicable
    /// gross AW; subtract §53 deduction (−0.2 ct/kWh) before storing in
    /// `verguetungssatz_ct`.
    pub biomasse_guelle_anteil: Option<rust_decimal::Decimal>,

    /// § 39i Abs. 1 EEG 2023 — share of Getreidekorn und Mais in the mass fed to
    /// the Biogaserzeugung over the calendar year (0.0–1.0).
    ///
    /// The cap applies only to a plant holding a Zuschlag and steps down by the
    /// Gebotstermin: 40 % (2023), 35 % (2024 – 24.02.2025), 30 % (26.02.2025 –
    /// 2025), 25 % (2026–2028). Exceeding it leaves no § 19 Abs. 1 claim, and
    /// the period settles as `KeinAnspruch` at EUR 0.
    ///
    /// `None` is treated as 0.00 at settlement time — the cap cannot be breached
    /// by a plant that has not submitted fuel composition data.
    pub biomasse_getreide_mais_anteil: Option<rust_decimal::Decimal>,
}

pub(crate) fn parse_pilot_wind_basis(
    value: Option<&str>,
) -> anyhow::Result<Option<eeg_billing::negativpreis::PilotWindBasis>> {
    use serde::de::value::{Error, StrDeserializer};
    value
        .map(|code| {
            eeg_billing::negativpreis::PilotWindBasis::deserialize(StrDeserializer::<Error>::new(
                code,
            ))
        })
        .transpose()
        .context("unknown pilot_wind_basis")
}

fn default_ueberschuss() -> String {
    "UEBERSCHUSS".to_owned()
}

/// Stored plant record returned by GET endpoints.
#[derive(Debug, Serialize, sqlx::FromRow, schemars::JsonSchema, utoipa::ToSchema)]
pub struct AnlageRow {
    pub tr_id: String,
    pub tenant: String,
    pub malo_id: String,
    /// Qualified feed-in contract reference, when the plant is settled under a contract.
    pub feed_in_contract: Option<String>,
    pub melo_id: Option<String>,
    pub eeg_gesetz: i16,
    #[schemars(with = "String", extend("format" = "date"))]
    #[schema(value_type = String, format = Date)]
    pub inbetriebnahme: Date,
    #[schemars(with = "String", extend("format" = "decimal"))]
    #[schema(value_type = String, format = "decimal")]
    pub leistung_kwp: Decimal,
    pub erzeugungsart: String,
    #[schemars(with = "String", extend("format" = "decimal"))]
    #[schema(value_type = String, format = "decimal")]
    pub verguetungssatz_ct: Decimal,
    pub verguetungsform: String,
    /// The EEG Förderende, or `NULL` for a plant that has none.
    ///
    /// § 25 Abs. 1 EEG 2023 dates the EEG claim in years. § 8 KWKG does not: it
    /// measures the Zuschlag in Vollbenutzungsstunden (Abs. 1–3) and caps each
    /// calendar year separately (Abs. 4), and both are counters against
    /// generation. A KWK plant therefore has no calendar Förderende and this is
    /// `NULL` for it — `kwk_max_kwh` is what ends its Zuschlag.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub foerderendedatum: Option<Date>,
    pub settlement_model: String,
    pub direktvermarktung: bool,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub direktverm_aw_ct: Option<Decimal>,
    pub direktverm_mp_id: Option<String>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub mieter_zuschlag_ct: Option<Decimal>,
    pub ausschreibungs_zuschlag_id: Option<String>,
    pub ist_repowering: bool,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub ursprungs_inbetriebnahme: Option<Date>,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub repowering_datum: Option<Date>,
    pub parent_tr_id: Option<String>,
    pub kwk_anlagenart: Option<String>,
    pub kwk_verwendung: Option<String>,
    /// § 7 Abs. 1 Satz 2 KWKG — whether the BMWK Feststellung is published.
    pub kwk_bmwk_feststellung: bool,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c aa KWKG — BImSchG-Genehmigung erteilt am.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub kwk_bimschg_genehmigung: Option<Date>,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c bb KWKG — verbindliche Bestellung am.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub kwk_verbindliche_bestellung: Option<Date>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub kwk_kostenanteil: Option<Decimal>,
    pub kwk_foerderdauer_h: Option<i32>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub kwk_strom_kwh_gesamt: Option<Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub kwk_kwh_jahr: Option<Decimal>,
    pub kwk_kwh_jahr_year: Option<i16>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub flex_leistung_kw: Option<Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub flex_praemie_ct_kwh: Option<Decimal>,
    pub status: String,
    // MaStR + Bankverbindung
    pub mastr_registriert: bool,
    pub mastr_nummer: Option<String>,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub mastr_datum: Option<Date>,
    /// The operator behind the plant (`einspeiser.einspeiser_id`).
    pub einspeiser_id: String,
    pub notes: Option<String>,
    // Plant attributes
    pub inbetriebnahme_typ: Option<String>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub wind_guetegrad: Option<Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub wind_korrekturfaktor: Option<Decimal>,
    // §36h Abs. 2: JSONB Vec<GuetefaktorReeval> (year 6/11/16 re-evaluations)
    /// A JSON array of `eeg_billing::wind::GuetefaktorReeval` objects; their fields are that crate's and are
    /// not described here.
    #[schemars(with = "Option<Vec<serde_json::Map<String, serde_json::Value>>>")]
    #[schema(value_type = Option<Vec<Object>>)]
    pub wind_guetefaktor_reevaluations: Option<serde_json::Value>,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub fernsteuerbarkeit_datum: Option<Date>,
    /// § 9 Abs. 2 Satz 1 Nr. 1 / Nr. 2 lit. a — ferngesteuerte Reduzierung.
    pub sect9_fernsteuerbarkeit: bool,
    /// § 9 Abs. 2 Satz 1 Nr. 2 lit. b / Nr. 3 — 60 % Wirkleistungsbegrenzung.
    pub sect9_begrenzung_60: bool,
    /// Wechselrichterleistung in VA, for the Abs. 2 Satz 4 Steckersolar carve-out.
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub wechselrichterleistung_va: Option<Decimal>,
    // Settlement lifecycle
    pub settlement_state: Option<String>,
    // §51b EEG 2023 biogas Ausschreibungsanlage
    pub is_biogas_sect51b: bool,
    // Ausschreibung lifecycle (§36e/§37e/§39e Erlöschen des Zuschlags)
    /// §22 EEG 2023 — the awarded anzulegender Wert (ct/kWh).
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub zuschlagswert_ct: Option<Decimal>,
    /// Date of the BNetzA award notification.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub zuschlag_datum: Option<Date>,
    /// Date of the awarded tender round (§ 100 Abs. 1, 37 and 46 EEG 2023).
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub gebotstermin: Option<Date>,
    /// §39n EEG 2023 — Innovationsausschreibung.
    pub ist_innovationsausschreibung: bool,
    /// §22b EEG 2023 — Bürgerenergiegesellschaft (§3 Nr. 15).
    pub ist_buergerenergie: bool,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub zuschlag_erloeschen_datum: Option<Date>,
    // §52 Abs. 1 Nr. 11 — the one §52 clock einsd owns end to end. Every other
    // breach lives in `eeg_pflichtverstoesse`.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub mastr_violation_start: Option<Date>,
    /// § 19 Abs. 3b / 3c EEG 2023 — `KEINE` | `ABGRENZUNG` | `PAUSCHAL`. Anlage 1
    /// Nr. 2 Satz 3 moves a plant claiming either option onto the
    /// Jahresmarktwert whatever its vintage.
    pub speicher_option: String,
    // §21b Abs. 1 Satz 2 — the effective date of the last Veräußerungsform switch
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub last_veraeusserungsform_switch: Option<Date>,
    // §51a cumulative RAW negative-price quarter-hours (drives effektives_foerderende)
    pub negative_price_qh_gesamt: i64,
    // §24 Erweiterung capacity blocks (migration 0003, JSONB)
    /// A JSON array of `eeg_billing::CapacityBlock` objects; their fields are that crate's and are
    /// not described here.
    #[schemars(with = "Option<Vec<serde_json::Map<String, serde_json::Value>>>")]
    #[schema(value_type = Option<Vec<Object>>)]
    pub capacity_blocks: Option<serde_json::Value>,
    // §§42–44 EEG 2023 biomass fuel composition
    pub biomasse_hauptbrennstoff: Option<String>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub biomasse_guelle_anteil: Option<Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub biomasse_getreide_mais_anteil: Option<Decimal>,
    // §44b Biogas annual quota tracking
    #[schemars(with = "String", extend("format" = "decimal"))]
    #[schema(value_type = String, format = "decimal")]
    pub biogas_quota_kwh_ytd: Decimal,
    pub biogas_quota_ytd_year: Option<i16>,
    // §51 Abs. 2 Nr. 1 iMSys rollout datum
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub imesys_rollout_datum: Option<Date>,
    pub pilot_wind_basis: Option<String>,
    // § 102 EEG 2027: the day the operator declared §§ 51 and 51a applicable
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub sect51_optin_erklaert_am: Option<Date>,
    /// § 3 Nr. 36b EEG — the day the Nulleinspeisung was declared.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub nulleinspeisung_erklaert_am: Option<Date>,
    /// The first day the plant no longer runs as a Nulleinspeiseanlage.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub nulleinspeisung_beendet_am: Option<Date>,
    /// § 100 Abs. 7 EEG 2023 — a claim to the Einspeisevergütung on 31.12.2020.
    pub verguetungsanspruch_ende_2020: Option<bool>,
    // §21c notification tracking
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub veraeusserungsform_notification_sent_at: Option<OffsetDateTime>,
    /// When the 180-day Förderende alert was emitted; NULL until it is.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub foerderung_alert_sent_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    #[schema(value_type = String, format = DateTime)]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    #[schema(value_type = String, format = DateTime)]
    pub updated_at: OffsetDateTime,
}

fn default_mastr_true() -> bool {
    true
}

impl AnlageRow {
    /// Which of the two § 9 Abs. 2 routes this plant carries.
    #[must_use]
    pub fn sect9_erfuellung(&self) -> eeg_billing::settlement_state::Sect9Erfuellung {
        eeg_billing::settlement_state::Sect9Erfuellung {
            fernsteuerbarkeit: self.sect9_fernsteuerbarkeit,
            begrenzung_60: self.sect9_begrenzung_60,
        }
    }

    /// The plant facts § 9 Abs. 2 stages its obligation by.
    ///
    /// The 60 % cap of Satz 1 Nr. 2 lit. b and Nr. 3 binds only Anlagen „die der
    /// Einspeisevergütung oder dem Mieterstromzuschlag nach § 19 Absatz 1
    /// Nummer 2 oder Nummer 3 zugeordnet sind", and Nr. 3 additionally every
    /// KWK-Anlage — both read off `settlement_model`, which already names the
    /// § 19 claim.
    #[must_use]
    pub fn sect9_anlage(&self) -> eeg_billing::settlement_state::Sect9Anlage {
        eeg_billing::settlement_state::Sect9Anlage {
            leistung_kwp: self.leistung_kwp,
            inbetriebnahme: self.inbetriebnahme,
            erzeugungsart: eeg_billing::ErzeugungsArt::from_db_str(&self.erzeugungsart).ok(),
            einspeiseverguetung_oder_mieterstrom: matches!(
                self.settlement_model.as_str(),
                VERGUETUNG | AUSFALLVERGUETUNG | UNENTGELTLICHE_ABNAHME | MIETERSTROM
            ),
            ist_kwk_anlage: self.settlement_model == KWKG_ZUSCHLAG,
            wechselrichterleistung_va: self.wechselrichterleistung_va,
        }
    }
}

/// A registration that names no Veräußerungsform where the operator's
/// `[policy] sect21c_ohne_zuordnung` decides none for it.
#[derive(Debug, thiserror::Error)]
#[error(
    "the plant names no settlement_model and `[policy] sect21c_ohne_zuordnung = \"{policy}\"` \
     assigns it none: name the Veräußerungsform (§ 21c Abs. 1 Satz 1 EEG 2023)"
)]
pub struct VeraeusserungsformMissing {
    /// The setting's value.
    pub policy: &'static str,
}

/// The Veräußerungsform a registration without one is assigned under the
/// operator's reading of § 21c Abs. 1 Satz 3 EEG 2023.
///
/// # Errors
///
/// [`VeraeusserungsformMissing`] where the reading assigns none — always under
/// `angabe_verlangen`, and from 200 kW under `unentgeltliche_abnahme`.
pub fn ohne_zuordnung(
    policy: crate::config::Sect21cOhneZuordnung,
    leistung_kwp: Decimal,
) -> Result<&'static str, VeraeusserungsformMissing> {
    use crate::config::Sect21cOhneZuordnung as P;
    match policy {
        P::Einspeiseverguetung => Ok(VERGUETUNG),
        // Satz 3: „Anlagen mit einer installierten Leistung von weniger als
        // 200 Kilowatt".
        P::UnentgeltlicheAbnahme if leistung_kwp < Decimal::from(200u16) => {
            Ok(crate::models::UNENTGELTLICHE_ABNAHME)
        }
        P::UnentgeltlicheAbnahme | P::AngabeVerlangen => Err(VeraeusserungsformMissing {
            policy: mako_service::policy::PolicyChoice::name(policy),
        }),
    }
}

pub async fn upsert_anlage(
    pool: &PgPool,
    tenant: &str,
    ohne_zuordnung_policy: crate::config::Sect21cOhneZuordnung,
    mut req: AnlageUpsertRequest,
) -> anyhow::Result<()> {
    if req.settlement_model.trim().is_empty() {
        req.settlement_model = ohne_zuordnung(ohne_zuordnung_policy, req.leistung_kwp)?.to_owned();
    }

    // Refuse a registration the settlement could not honestly act on — most of
    // all a Marktprämie model with no anzulegender Wert, which would settle to
    // EUR 0 every month and emit a payout event for it.
    crate::validate::check(&req).map_err(|e| anyhow::anyhow!("{e}"))?;

    use time::format_description::well_known::Iso8601;
    let inbetriebnahme =
        Date::parse(&req.inbetriebnahme, &Iso8601::DEFAULT).context("parse inbetriebnahme")?;

    let repowering_datum = req
        .repowering_datum
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse repowering_datum")?;

    let kwk_bimschg_genehmigung = req
        .kwk_bimschg_genehmigung
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse kwk_bimschg_genehmigung")?;
    let kwk_verbindliche_bestellung = req
        .kwk_verbindliche_bestellung
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse kwk_verbindliche_bestellung")?;

    let ursprungs_inbetriebnahme = req
        .ursprungs_inbetriebnahme
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse ursprungs_inbetriebnahme")?;

    let mastr_datum = req
        .mastr_datum
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse mastr_datum")?;

    let sect51_optin_erklaert_am = req
        .sect51_optin_erklaert_am
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse sect51_optin_erklaert_am")?;
    let nulleinspeisung_erklaert_am = req
        .nulleinspeisung_erklaert_am
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse nulleinspeisung_erklaert_am")?;
    let nulleinspeisung_beendet_am = req
        .nulleinspeisung_beendet_am
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse nulleinspeisung_beendet_am")?;
    if let Some(ende) = nulleinspeisung_beendet_am {
        anyhow::ensure!(
            nulleinspeisung_erklaert_am.is_some_and(|ab| ab < ende),
            "nulleinspeisung_beendet_am needs an earlier nulleinspeisung_erklaert_am"
        );
    }

    let fernsteuerbarkeit_datum = req
        .fernsteuerbarkeit_datum
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse fernsteuerbarkeit_datum")?;

    let zuschlag_erloeschen_datum = req
        .zuschlag_erloeschen_datum
        .as_deref()
        .map(|s| Date::parse(s, &Iso8601::DEFAULT))
        .transpose()
        .context("parse zuschlag_erloeschen_datum")?;

    let ist_repowering = req.ist_repowering.unwrap_or(false);

    // ── § 8 Abs. 1–3 KWKG — Vollbenutzungsstunden ───────────────────────────
    // Stated explicitly or derived from the Anlagenart and the Kostenanteil.
    let kwk_anlagenart = req
        .kwk_anlagenart
        .as_deref()
        .map(parse_kwk_anlagenart)
        .transpose()?;
    let kwk_vollbenutzungsstunden: Option<i32> = req.kwk_foerderdauer_h.or_else(|| {
        kwk_anlagenart.and_then(|anlagenart| {
            eeg_billing::kwkg::foerderdauer_vollbenutzungsstunden(
                &eeg_billing::KwkFoerderdauerInput {
                    anlagenart,
                    kostenanteil: req.kwk_kostenanteil,
                    jahre_seit_dauerbetrieb: req.kwk_jahre_seit_dauerbetrieb,
                    ist_dampfsammelschiene_ueber_50_mw: req
                        .kwk_ist_dampfsammelschiene_ueber_50_mw
                        .unwrap_or(false),
                },
            )
            .and_then(|h| i32::try_from(h).ok())
        })
    });

    // ── foerderendedatum ────────────────────────────────────────────────────
    //
    // §25 Abs. 1 EEG 2023: 20 years, extended to 31 December of the twentieth
    // year where the anzulegender Wert is *gesetzlich bestimmt*. A plant whose
    // AW came out of a BNetzA tender does not get Satz 2 and ends on the exact
    // anniversary — for onshore wind from the latest start § 36i allows, so
    // `validate::check` requires its zuschlag_datum and gebotstermin. A
    // Vollrepowering is a fresh Inbetriebnahme (§3 Nr. 30) and restarts the
    // clock.
    //
    // KWKG is a different statute: § 8 caps the Zuschlag of *every* KWK plant in
    // Vollbenutzungsstunden (Abs. 1–3) and caps each calendar year separately
    // („pro Kalenderjahr […] für **bis zu**", Abs. 4). Both are counters against
    // generation, and Abs. 4's is a ceiling on a year rather than a rate the
    // plant is assumed to draw at — a plant running fewer hours than the cap
    // simply takes longer. No calendar date follows from either, so a KWK plant
    // gets none: the column stays NULL and `kwk_max_kwh` ends the Zuschlag.
    let is_ausschreibung = req.ausschreibungs_zuschlag_id.is_some();
    let zuschlag_datum = req
        .zuschlag_datum
        .as_deref()
        .map(|d| Date::parse(d, &time::format_description::well_known::Iso8601::DATE))
        .transpose()
        .map_err(|e| anyhow::anyhow!("zuschlag_datum: {e}"))?;
    let gebotstermin = req
        .gebotstermin
        .as_deref()
        .map(|d| Date::parse(d, &time::format_description::well_known::Iso8601::DATE))
        .transpose()
        .map_err(|e| anyhow::anyhow!("gebotstermin: {e}"))?;
    let foerderendedatum: Option<Date> = if kwk_vollbenutzungsstunden.is_some() {
        None
    } else if ist_repowering {
        let basis = repowering_datum.unwrap_or(inbetriebnahme);
        Some(
            eeg_billing::foerderendedatum_repowering(basis)
                .context("compute repowering foerderendedatum")?,
        )
    } else if let Some(zuschlag_am) =
        zuschlag_datum.filter(|_| is_ausschreibung && req.erzeugungsart == "WIND_ONSHORE")
    {
        Some(
            eeg_billing::foerderendedatum_wind_ausschreibung(
                inbetriebnahme,
                gebotstermin.context("a tendered WIND_ONSHORE plant needs gebotstermin")?,
                zuschlag_am,
            )
            .context("compute wind tender foerderendedatum")?,
        )
    } else if is_ausschreibung {
        Some(
            eeg_billing::foerderendedatum_eeg_ausschreibung(inbetriebnahme)
                .context("compute tender foerderendedatum")?,
        )
    } else {
        Some(
            eeg_billing::foerderendedatum_eeg(inbetriebnahme)
                .context("compute statutory foerderendedatum")?,
        )
    };

    let settlement_model = if req.direktvermarktung.unwrap_or(false) {
        "DIREKTVERMARKTUNG"
    } else {
        &req.settlement_model
    };

    sqlx::query(
        r"INSERT INTO eeg_anlagen (
               tr_id, tenant, malo_id, melo_id, eeg_gesetz, inbetriebnahme,
               leistung_kwp, erzeugungsart, verguetungssatz_ct, verguetungsform, foerderendedatum,
               direktvermarktung, direktverm_aw_ct, direktverm_mp_id,
               settlement_model, mieter_zuschlag_ct, ausschreibungs_zuschlag_id,
               ist_repowering, ursprungs_inbetriebnahme, repowering_datum,
               parent_tr_id,
               kwk_foerderdauer_h, kwk_anlagenart, kwk_verwendung, kwk_kostenanteil,
               kwk_bmwk_feststellung, kwk_bimschg_genehmigung, kwk_verbindliche_bestellung,
               flex_leistung_kw, flex_praemie_ct_kwh,
               mastr_registriert, mastr_nummer, mastr_datum, mastr_violation_start,
               einspeiser_id,
               notes, is_biogas_sect51b, zuschlag_erloeschen_datum,
               biomasse_hauptbrennstoff, biomasse_guelle_anteil, biomasse_getreide_mais_anteil,
               zuschlagswert_ct, zuschlag_datum,
               ist_innovationsausschreibung, ist_buergerenergie, pilot_wind_basis,
               sect51_optin_erklaert_am, sect9_fernsteuerbarkeit, fernsteuerbarkeit_datum,
               sect9_begrenzung_60, wechselrichterleistung_va,
               gebotstermin, feed_in_contract, verguetungsanspruch_ende_2020,
               nulleinspeisung_erklaert_am, nulleinspeisung_beendet_am,
               updated_at
           ) VALUES (
               $1, $2, $3, $4, $5, $6,
               $7, $8, $9, $40, $10,
               $11, $12, $13, $14, $15, $16,
               $17, $18, $19,
               $20,
               $21, $22, $44, $45,
               $46, $50, $51,
               $23, $24,
               $25, $26, $27, CASE WHEN $25 THEN NULL ELSE heute() END,
               $28,
               $29, $30, $31,
               $32, $33, $34,
               $35, $36,
               $37, $38, $39,
               $41, $42, $43,
               $47, $48,
               $49, $52, $53,
               $54, $55,
               now()
           )
           ON CONFLICT (tr_id, tenant) DO UPDATE SET
               malo_id                   = EXCLUDED.malo_id,
               melo_id                   = EXCLUDED.melo_id,
               eeg_gesetz                = EXCLUDED.eeg_gesetz,
               inbetriebnahme            = EXCLUDED.inbetriebnahme,
               leistung_kwp              = EXCLUDED.leistung_kwp,
               erzeugungsart             = EXCLUDED.erzeugungsart,
               verguetungssatz_ct        = EXCLUDED.verguetungssatz_ct,
               verguetungsform           = EXCLUDED.verguetungsform,
               foerderendedatum          = EXCLUDED.foerderendedatum,
               direktvermarktung         = EXCLUDED.direktvermarktung,
               direktverm_aw_ct          = EXCLUDED.direktverm_aw_ct,
               direktverm_mp_id          = EXCLUDED.direktverm_mp_id,
               settlement_model          = EXCLUDED.settlement_model,
               mieter_zuschlag_ct        = EXCLUDED.mieter_zuschlag_ct,
               ausschreibungs_zuschlag_id = EXCLUDED.ausschreibungs_zuschlag_id,
               zuschlagswert_ct          = EXCLUDED.zuschlagswert_ct,
               zuschlag_datum            = EXCLUDED.zuschlag_datum,
               gebotstermin              = EXCLUDED.gebotstermin,
               ist_innovationsausschreibung = EXCLUDED.ist_innovationsausschreibung,
               ist_buergerenergie        = EXCLUDED.ist_buergerenergie,
               pilot_wind_basis       = EXCLUDED.pilot_wind_basis,
               sect51_optin_erklaert_am  = EXCLUDED.sect51_optin_erklaert_am,
               sect9_fernsteuerbarkeit   = EXCLUDED.sect9_fernsteuerbarkeit,
               sect9_begrenzung_60       = EXCLUDED.sect9_begrenzung_60,
               wechselrichterleistung_va = EXCLUDED.wechselrichterleistung_va,
               fernsteuerbarkeit_datum   = EXCLUDED.fernsteuerbarkeit_datum,
               ist_repowering            = EXCLUDED.ist_repowering,
               ursprungs_inbetriebnahme  = EXCLUDED.ursprungs_inbetriebnahme,
               repowering_datum          = EXCLUDED.repowering_datum,
               parent_tr_id              = EXCLUDED.parent_tr_id,
               kwk_foerderdauer_h        = EXCLUDED.kwk_foerderdauer_h,
               kwk_anlagenart            = EXCLUDED.kwk_anlagenart,
               kwk_verwendung            = EXCLUDED.kwk_verwendung,
               kwk_bmwk_feststellung     = EXCLUDED.kwk_bmwk_feststellung,
               kwk_bimschg_genehmigung   = EXCLUDED.kwk_bimschg_genehmigung,
               kwk_verbindliche_bestellung = EXCLUDED.kwk_verbindliche_bestellung,
               kwk_kostenanteil          = EXCLUDED.kwk_kostenanteil,
               flex_leistung_kw          = EXCLUDED.flex_leistung_kw,
               flex_praemie_ct_kwh       = EXCLUDED.flex_praemie_ct_kwh,
               mastr_registriert         = EXCLUDED.mastr_registriert,
               mastr_nummer              = COALESCE(EXCLUDED.mastr_nummer, eeg_anlagen.mastr_nummer),
               mastr_datum               = COALESCE(EXCLUDED.mastr_datum, eeg_anlagen.mastr_datum),
               -- § 52 Abs. 1 Nr. 11 EEG 2023: the penalty accrues from the day
               -- the NB registered the plant and noted the missing MaStR entry,
               -- so the start is set once and kept until the entry is confirmed.
               mastr_violation_start     = CASE
                                               WHEN EXCLUDED.mastr_registriert THEN NULL
                                               ELSE COALESCE(eeg_anlagen.mastr_violation_start, heute())
                                           END,
               einspeiser_id             = EXCLUDED.einspeiser_id,
               feed_in_contract          = EXCLUDED.feed_in_contract,
               verguetungsanspruch_ende_2020 = EXCLUDED.verguetungsanspruch_ende_2020,
               nulleinspeisung_erklaert_am = EXCLUDED.nulleinspeisung_erklaert_am,
               nulleinspeisung_beendet_am = EXCLUDED.nulleinspeisung_beendet_am,
               notes                     = EXCLUDED.notes,
               is_biogas_sect51b         = EXCLUDED.is_biogas_sect51b,
               zuschlag_erloeschen_datum = EXCLUDED.zuschlag_erloeschen_datum,
               biomasse_hauptbrennstoff  = EXCLUDED.biomasse_hauptbrennstoff,
               biomasse_guelle_anteil    = EXCLUDED.biomasse_guelle_anteil,
               biomasse_getreide_mais_anteil = EXCLUDED.biomasse_getreide_mais_anteil,
               updated_at                = now()",
    )
    .bind(&req.tr_id)
    .bind(tenant)
    .bind(&req.malo_id)
    .bind(&req.melo_id)
    .bind(req.eeg_gesetz)
    .bind(inbetriebnahme)
    .bind(req.leistung_kwp)
    .bind(&req.erzeugungsart)
    .bind(req.verguetungssatz_ct)
    .bind(foerderendedatum)
    .bind(req.direktvermarktung.unwrap_or(false))
    .bind(req.direktverm_aw_ct)
    .bind(&req.direktverm_mp_id)
    .bind(settlement_model)
    .bind(req.mieter_zuschlag_ct)
    .bind(&req.ausschreibungs_zuschlag_id)
    .bind(ist_repowering)
    .bind(ursprungs_inbetriebnahme)
    .bind(repowering_datum)
    .bind(&req.parent_tr_id)
    .bind(kwk_vollbenutzungsstunden)
    .bind(&req.kwk_anlagenart)
    .bind(req.flex_leistung_kw)
    .bind(req.flex_praemie_ct_kwh)
    .bind(req.mastr_registriert)
    .bind(&req.mastr_nummer)
    .bind(mastr_datum)
    .bind(&req.einspeiser_id)
    .bind(&req.notes)
    .bind(req.is_biogas_sect51b)
    .bind(zuschlag_erloeschen_datum)
    .bind(&req.biomasse_hauptbrennstoff)
    .bind(req.biomasse_guelle_anteil)
    .bind(req.biomasse_getreide_mais_anteil)
    .bind(req.zuschlagswert_ct)
    .bind(zuschlag_datum)
    .bind(req.ist_innovationsausschreibung.unwrap_or(false))
    .bind(req.ist_buergerenergie.unwrap_or(false))
    .bind(req.pilot_wind_basis) // $39
    .bind(&req.verguetungsform) // $40
    .bind(sect51_optin_erklaert_am) // $41
    .bind(req.sect9_fernsteuerbarkeit) // $42
    .bind(fernsteuerbarkeit_datum) // $43
    .bind(&req.kwk_verwendung) // $44
    .bind(req.kwk_kostenanteil) // $45
    .bind(req.kwk_bmwk_feststellung.unwrap_or(false)) // $46
    .bind(req.sect9_begrenzung_60) // $47
    .bind(req.wechselrichterleistung_va) // $48
    .bind(gebotstermin) // $49
    .bind(kwk_bimschg_genehmigung) // $50
    .bind(kwk_verbindliche_bestellung) // $51
    .bind(&req.feed_in_contract) // $52
    .bind(req.verguetungsanspruch_ende_2020) // $53
    .bind(nulleinspeisung_erklaert_am) // $54
    .bind(nulleinspeisung_beendet_am) // $55
    .execute(pool)
    .await
    .map_err(|e| {
        // The only foreign key on this table is the operator. Naming the field
        // beats leaking the constraint name to an API client.
        if e.as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint)
            == Some("fk_anlage_einspeiser")
        {
            anyhow::anyhow!(
                "einspeiser_id {:?} is not a registered Anlagenbetreiber",
                req.einspeiser_id
            )
        } else if e
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint)
            == Some("ausgefoerdert_anspruch")
        {
            anyhow::anyhow!(
                "POST_EEG_SPOT requires verguetungsanspruch_ende_2020 = true: \
                 § 100 Abs. 7 EEG 2023 pays only a plant that had a claim to the \
                 Einspeisevergütung on 31.12.2020"
            )
        } else {
            anyhow::Error::new(e)
        }
    })
    .context("upsert eeg_anlage")?;

    Ok(())
}

pub async fn fetch_anlage_conn(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    tr_id: &str,
) -> anyhow::Result<Option<AnlageRow>> {
    sqlx::query_as::<_, AnlageRow>("SELECT * FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2")
        .bind(tr_id)
        .bind(tenant)
        .fetch_optional(&mut *conn)
        .await
        .context("fetch plant")
}

pub async fn fetch_anlage(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
) -> anyhow::Result<Option<AnlageRow>> {
    sqlx::query_as::<_, AnlageRow>("SELECT * FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2")
        .bind(tr_id)
        .bind(tenant)
        .fetch_optional(pool)
        .await
        .context("fetch eeg_anlage")
}

#[derive(Debug, Deserialize)]
pub struct AnlagenQuery {
    pub malo_id: Option<String>,
    pub erzeugungsart: Option<String>,
    pub settlement_model: Option<String>,
    pub status: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list_anlagen(
    pool: &PgPool,
    tenant: &str,
    q: &AnlagenQuery,
) -> anyhow::Result<Vec<AnlageRow>> {
    sqlx::query_as::<_, AnlageRow>(
        r"SELECT * FROM eeg_anlagen
          WHERE tenant = $1
            AND ($2::text IS NULL OR malo_id = $2)
            AND ($3::text IS NULL OR erzeugungsart = $3)
            AND ($4::text IS NULL OR settlement_model = $4)
            AND ($5::text IS NULL OR status = $5)
          ORDER BY foerderendedatum ASC
          LIMIT $6",
    )
    .bind(tenant)
    .bind(&q.malo_id)
    .bind(&q.erzeugungsart)
    .bind(&q.settlement_model)
    .bind(q.status.as_deref().or(Some("aktiv")))
    .bind(q.limit.unwrap_or(200).min(2000))
    .fetch_all(pool)
    .await
    .context("list eeg_anlagen")
}

/// Expiring plants that have not been alerted yet.
///
/// The alert worker sweeps every six hours over a 180-day window, so without
/// this filter each expiring plant produced hundreds of identical CloudEvents.
/// `GET /api/v1/anlagen/foerderung-auslaufend` deliberately keeps the unfiltered
/// view — a dashboard wants the whole window, an event stream wants the edge.
pub async fn list_expiring_unalerted(
    pool: &PgPool,
    tenant: &str,
    horizon_days: i32,
) -> anyhow::Result<Vec<AnlageRow>> {
    sqlx::query_as::<_, AnlageRow>(
        r"SELECT * FROM eeg_anlagen
          WHERE tenant = $1
            AND status = 'aktiv'
            AND foerderung_alert_sent_at IS NULL
            AND foerderendedatum BETWEEN heute() AND heute() + ($2 * INTERVAL '1 day')
          ORDER BY foerderendedatum ASC",
    )
    .bind(tenant)
    .bind(horizon_days)
    .fetch_all(pool)
    .await
    .context("list_expiring_unalerted")
}

/// Record that the Förderende alert has been emitted for a plant.
pub async fn mark_foerderung_alert_sent(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    tr_id: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE eeg_anlagen SET foerderung_alert_sent_at = now() \
         WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(tr_id)
    .bind(tenant)
    .execute(executor)
    .await
    .context("mark_foerderung_alert_sent")?;
    Ok(())
}

pub async fn decommission_anlage(pool: &PgPool, tenant: &str, tr_id: &str) -> anyhow::Result<bool> {
    let rows = sqlx::query(
        "UPDATE eeg_anlagen SET status = 'abgemeldet', updated_at = now() \
         WHERE tr_id = $1 AND tenant = $2 AND status = 'aktiv'",
    )
    .bind(tr_id)
    .bind(tenant)
    .execute(pool)
    .await
    .context("decommission_anlage")?;
    Ok(rows.rows_affected() > 0)
}

/// Why and what a correction settlement supersedes (§ 147 AO / GoBD).
#[derive(Debug, Clone)]
pub struct Korrektur {
    /// The receipt being superseded. `None` when the period has none yet — the
    /// correction is still recorded as one, because the operator asked for it.
    pub original_id: Option<uuid::Uuid>,
    /// The statutory reason class, forwarded to the settlement engine so the
    /// audit positions are labelled as a correction.
    pub reason: eeg_billing::scheme::CorrectionReason,
    /// Free-text detail for the audit trail.
    pub detail: Option<String>,
}

impl Korrektur {
    /// The reason as stored in `settlement_receipts.correction_reason`.
    #[must_use]
    pub fn reason_text(&self) -> String {
        match &self.detail {
            Some(d) => format!("{:?}: {d}", self.reason),
            None => format!("{:?}", self.reason),
        }
    }
}

/// Input for a monthly settlement calculation.
pub struct SettleInput {
    pub tr_id: String,
    pub tenant: String,
    /// Marktlokation of the plant — the Anlagenbetreiber, recipient of the §14 UStG
    /// Gutschrift (the Gutschriftverfahren has the NB *issue* the document).
    pub malo_id: String,
    /// MaStR-Nummer of the plant, which the Gutschrift states (§ 26 Abs. 3 EEG 2027).
    pub mastr_nummer: Option<String>,
    pub billing_year: i16,
    pub billing_month: i16,
    pub einspeisemenge_kwh: Option<Decimal>,
    pub epex_avg_ct_kwh: Option<Decimal>,
    pub settlement_model: String,
    pub verguetungssatz_ct: Decimal,
    pub direktverm_aw_ct: Option<Decimal>,
    pub mieter_zuschlag_ct: Option<Decimal>,
    pub flex_praemie_ct_kwh: Option<Decimal>,
    pub kwk_strom_kwh_gesamt: Option<Decimal>,
    pub kwk_max_kwh: Option<Decimal>,
    /// § 8 Abs. 4 KWKG — kWh already paid the Zuschlag on in `kwk_kwh_jahr_year`.
    pub kwk_kwh_jahr: Option<Decimal>,
    /// The calendar year `kwk_kwh_jahr` tracks.
    pub kwk_kwh_jahr_year: Option<i16>,
    /// § 6 Abs. 1 KWKG — the plant's class, as stored.
    pub kwk_anlagenart: Option<String>,
    /// § 7 KWKG — what the KWK-Strom is used for, as stored.
    pub kwk_verwendung: Option<String>,
    /// § 7 Abs. 1 Satz 2 KWKG — whether the BMWK Feststellung is published.
    pub kwk_bmwk_feststellung: bool,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c aa KWKG — BImSchG-Genehmigung erteilt am.
    pub kwk_bimschg_genehmigung: Option<Date>,
    /// § 6 Abs. 1 Satz 1 Nr. 1 lit. c bb KWKG — verbindliche Bestellung am.
    pub kwk_verbindliche_bestellung: Option<Date>,
    /// Derived from `mastr_registriert` in `run_settlement` — not set by caller.
    pub sanktion: Option<eeg_billing::SanktionAlt>,
    pub kwh_during_negative_epex: Option<Decimal>,
    /// Plant commissioning date — forwarded to `eeg-billing` for §51 EEG guard.
    pub inbetriebnahme: Option<Date>,
    /// Installed peak power — used for §51 threshold check (≥100 kWp) and auto Managementprämie.
    pub leistung_kwp: Option<Decimal>,
    /// EEG subsidy end date — triggers automatic `FoerderungBeendet` when billing_date > foerderendedatum.
    pub foerderendedatum: Option<Date>,
    /// First day of the billing month — supplied for FoerderungBeendet auto-detection.
    pub billing_date: Option<Date>,
    /// EEG law year (e.g. 2017, 2021, 2023, 0 for KWKG) — determines version-specific
    /// §51 Negativpreisregel threshold and kW exemption.
    pub eeg_gesetz: i16,
    /// Plant technology type for §51 EEG 2017 kW exemption dispatch.
    pub erzeugungsart: String,
    /// Operator's declared VAT status — decides the feed-in Gutschrift USt
    /// (§19 Kleinunternehmer `E`/0 % vs. Regelbesteuerung `S`/19 %). Read from
    /// `einspeiser.ust_status`: the § 19 election is made by the person, so it is
    /// never per plant and never inferred from plant size.
    pub vat_status: Result<eeg_billing::ust::VatStatus, &'static str>,
    /// Whether the plant is registered in MaStR (Marktstammdatenregister).
    ///
    /// - `false` + EEG 2023  → Pflichtzahlung €10/kW/month (§52 Abs. 1 Nr. 11 EEG 2023)
    /// - `false` + EEG ≤2021 → `sanktion = Some(VerguetungAufNull)` (Vergütung = 0, old §47/§52 via §100)
    pub mastr_registriert: bool,
    /// §36h EEG — certified wind onshore Korrekturfaktor from the plant DB record.
    /// Forwarded directly to `eeg-billing` for MarketPremium wind plants.
    pub wind_korrekturfaktor: Option<Decimal>,
    /// § 9 Abs. 2 EEG — which of the two routes the plant carries.
    pub sect9_erfuellung: eeg_billing::settlement_state::Sect9Erfuellung,
    /// § 9 Abs. 2 EEG — the plant facts the obligation is staged by.
    pub sect9_anlage: eeg_billing::settlement_state::Sect9Anlage,
    /// Whether this is a §51b biogas Ausschreibungsanlage.
    pub is_biogas_sect51b: bool,
    /// §52 Abs. 1 EEG 2023 — every violation this plant is in for the period,
    /// derived by [`crate::sect52::derive_pflichtverstoesse`].
    ///
    /// Ignored for plants under the pre-2023 regime, where a breach reduces the
    /// Vergütung itself rather than charging a separate Pflichtzahlung.
    pub pflichtverstoesse: Vec<eeg_billing::Pflichtverstoss>,
    /// §21 Abs. 1 Satz 1 Nr. 3 — how long the plant has been on the
    /// Ausfallvergütung, including this period. `run_settlement` re-derives the
    /// §52 Abs. 1 violations under its own transaction and needs this to answer
    /// Nr. 5, which no plant column carries.
    pub ausfallverguetung_nutzung: crate::sect52::AusfallverguetungNutzung,
    /// §36e/§37e/§39e EEG 2023 — whether the Zuschlag has lapsed for this period.
    ///
    /// Derived from `zuschlag_erloeschen_datum` against the billing month rather
    /// than stored: the flag it replaced was read by the settlement and written by
    /// nothing, so the branch that stops settling a lapsed award never ran.
    pub award_expired: bool,
    /// BNetzA Zuschlag-ID for an Ausschreibungsanlage.
    pub ausschreibungs_zuschlag_id: Option<String>,
    /// §22 EEG 2023 — the awarded anzulegender Wert (ct/kWh).
    pub zuschlagswert_ct: Option<Decimal>,
    /// Date of the BNetzA award notification.
    pub zuschlag_datum: Option<Date>,
    /// Date of the awarded tender round (§ 100 Abs. 1, 37 and 46 EEG 2023).
    pub gebotstermin: Option<Date>,
    /// Anlage 1 Nr. 2 Satz 3 EEG 2023 — the plant claims under the § 19
    /// Abs. 3b/3c Abgrenzungs- oder Pauschaloption, which puts it on the
    /// Jahresmarktwert whatever its Inbetriebnahmedatum.
    pub speicher_abgrenzungs_oder_pauschaloption: bool,
    /// §39n EEG 2023 — Innovationsausschreibung.
    pub ist_innovationsausschreibung: bool,
    /// §22b EEG 2023 — Bürgerenergiegesellschaft (§3 Nr. 15).
    pub ist_buergerenergie: bool,
    /// §24 capacity blocks JSONB — deserialized in run_settlement.
    pub capacity_blocks_json: Option<serde_json::Value>,
    /// §13a EnWG (Redispatch 2.0) — kWh curtailed by NB; NB must compensate at AW rate.
    pub einspeisemanagement_kwh: Option<Decimal>,
    /// §51a EEG 2023 — quarter-hours during negative-price periods for Verlängerungsanspruch.
    pub negative_price_quarter_hours: Option<u64>,
    /// Feed-in in delivery intervals with a zero AW under § 51b.
    pub sect51b_low_price_kwh: Option<Decimal>,
    /// § 147 AO / GoBD — set when this run supersedes an earlier receipt.
    ///
    /// When `Some`, `run_settlement` inserts a new row with
    /// `is_correction = true` *beside* the original, which stays live and
    /// unchanged in `settlement_receipts`.
    ///
    /// It writes **no** `settlement_receipt_history` snapshot: a correction
    /// misses the partial unique index and overwrites nothing, so there is no
    /// row about to be lost. Only an *initial* settle snapshots, because its
    /// upsert replaces the existing row in place.
    pub correction: Option<Korrektur>,
    /// §44b Abs. 1 EEG 2023 — Biogas >100kW: eligible kWh for this billing period.
    /// Caller tracks cumulative annual kWh and passes `min(kwh, remaining_annual_quota)`.
    /// `None` = cap does not apply.
    pub biogas_sect44b_eligible_kwh: Option<Decimal>,
    /// Anlage 1 Nr. 3/4 EEG 2023 — technology-specific Jahresmarktwert.
    /// Alternative to `epex_avg_ct_kwh` for MarketPremium. `None` = auto-fetch.
    pub jahresmarktwert_ct_kwh: Option<Decimal>,
    /// §44b: year-to-date Einspeisemenge for the Biogas annual quota (from AnlageRow).
    pub biogas_quota_kwh_ytd: Decimal,
    /// §44b: calendar year the biogas_quota_kwh_ytd tracks (None = never settled).
    pub biogas_quota_ytd_year: Option<i16>,
    /// §51 Abs. 2 Nr. 1 EEG 2023: date iMSys was installed (None = not yet rolled out).
    pub imesys_rollout_datum: Option<Date>,
    /// Registered wind pilot designation.
    pub pilot_wind_basis: Option<eeg_billing::negativpreis::PilotWindBasis>,
    /// §51 Abs. 3 EEG: calendar days of an unreported negative-price period on
    /// the Ausfallvergütung. Zero when the figure was established.
    pub sect51_abs3_unreported_days: u32,
    /// The plant's § 102 declaration runs for this month
    /// ([`crate::settle::sect102_optin`]).
    pub sect102_optin: bool,
    /// § 100 Abs. 7 EEG 2023 — a claim to the Einspeisevergütung on 31.12.2020.
    pub verguetungsanspruch_ende_2020: Option<bool>,
    /// §3 EEG 2023: plant lifecycle type (Erstinbetriebnahme / Wiederinbetriebnahme / Repowering …).
    /// Stored as TEXT in `eeg_anlagen.inbetriebnahme_typ`; `None` = Erstinbetriebnahme.
    pub inbetriebnahme_typ: Option<String>,

    /// §§42–44 EEG 2023 — Biomass fuel composition for settlement enforcement.
    ///
    /// Derived from the three typed columns in `eeg_anlagen`.
    /// `None` for non-biomass plants (solar, wind, KWKG, hydro …).
    ///
    /// When `Some`, the settlement engine passes this directly to
    /// [`eeg_billing::calculate_settlement`], which enforces:
    /// - **§ 39i Abs. 1**: a bezuschlagte plant over its Getreide-und-Mais
    ///   Höchstanteil → `KeinAnspruch` (EUR 0)
    /// - **§44 Güllekleinanlage**: `ist_guellebonusanlage` recorded in audit positions
    pub biomasse: Option<eeg_billing::biomasse::BiomassSettlementData>,
    /// The payment is held under § 104 Abs. 1 EEG 2027
    /// ([`crate::settle::gehalten`]): the receipt is `gehalten`, with no
    /// Gutschrift and no payout.
    pub gehalten: bool,
    /// Whether the Netzbetreiber sets the month's § 52 Pflichtzahlung off
    /// against its § 19 Abs. 1 claim (§ 52 Abs. 6 Satz 2 EEG 2023).
    pub sect52_aufrechnen: bool,
}

#[derive(Debug, Serialize)]
pub struct SettleResult {
    /// The receipt this run wrote — for an initial settle the period's one
    /// initial receipt (a re-settle keeps its id), for a correction a new row.
    pub id: Uuid,
    /// This write's place in the period's receipt chain — one more than every
    /// write of the period before it, a re-settle of the initial receipt
    /// included. accountingd orders the chain by it.
    pub ketten_folge: i64,
    /// § 147 AO / GoBD — the receipt a correction supersedes; `None` for an
    /// initial settle. The receipt chain itself is the period
    /// (`tr_id`, `billing_year`, `billing_month`): every receipt in it states
    /// the period's whole amount, and the last one issued is the one in force.
    pub korrektur_von: Option<Uuid>,
    pub tr_id: String,
    pub billing_year: i16,
    pub billing_month: i16,
    pub settlement_model: String,
    pub einspeisemenge_kwh: Option<Decimal>,
    pub settlement_eur: Option<Decimal>,
    pub status: String,
    /// A calculated entitlement whose tax or document evidence needs review before payout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payout_hold_reason: Option<&'static str>,
    /// Number of the electricity purchase document.
    pub gutschrift_nummer: Option<String>,
    /// VAT on the electricity purchase document, zero for a § 19 UStG exemption.
    pub gutschrift_steuer_eur: Option<Decimal>,
    /// Brutto (net + USt) on the Gutschrift.
    pub gutschrift_brutto_eur: Option<Decimal>,
    /// §52 Abs. 2 EEG 2023 — the **cumulative** Pflichtzahlung owed to the
    /// Netzbetreiber as of this period, not this month's increment.
    ///
    /// §52 charges „pro Kilowatt … und Kalendermonat", so the claim grows with
    /// every month a breach subsists and the figure on each receipt is the
    /// running total. Summing two receipts double-counts; the later one
    /// supersedes the earlier. It is never netted into `settlement_eur`, which
    /// is the § 19 Abs. 1 claim the Gutschrift documents; the month's increment
    /// and an elected set-off are [`Self::sect52`].
    pub pflichtzahlung_kumuliert_eur: Option<Decimal>,
    /// What this month adds to the § 52 claim, what of it was set off against
    /// the month's § 19 Abs. 1 claim, and what stays owed
    /// ([`crate::sect52::sect52_monat`]). `None` where no § 52 claim runs.
    pub sect52: Option<crate::sect52::Sect52Monat>,
}

// ── §44b quota computation ─────────────────────────────────────────────────────

/// The one §53c figure in force over the whole period `[von, bis]`, from the
/// rows overlapping it (sorted by `effective_from`).
///
/// `None` when no row touches the period. A period in which the figure starts,
/// ends or changes has no single rate: §53c cuts the AW for the electricity
/// „der von der Stromsteuer … befreit ist", so the days before and after the
/// Stichtag differ, and settling the month at either figure misprices the
/// other part. Such a period is refused, naming the Stichtag.
///
/// # Errors
///
/// The refusal for a period straddling a change.
pub fn sect53c_satz_fuer_periode(
    zeilen: &[(Decimal, time::Date, Option<time::Date>)],
    von: time::Date,
    bis: time::Date,
) -> anyhow::Result<Option<Decimal>> {
    let Some((satz, _, _)) = zeilen.first() else {
        return Ok(None);
    };
    let uneinheitlich = |was: &str, tag: time::Date| {
        anyhow::anyhow!(
            "§53c: die Stromsteuerbefreiung {was} am {tag}, innerhalb des \
             Abrechnungszeitraums {von}–{bis}; er hat keinen einheitlichen Satz"
        )
    };
    // The first day of the period no row has covered yet.
    let mut offen = von;
    for (ct, beginn, ende) in zeilen {
        if *beginn > offen {
            return Err(if offen == von {
                uneinheitlich("beginnt", *beginn)
            } else {
                uneinheitlich("endet", offen.previous_day().unwrap_or(offen))
            });
        }
        if ct != satz {
            return Err(uneinheitlich("ändert sich", *beginn));
        }
        match ende {
            Some(e) if *e < bis => offen = e.next_day().unwrap_or(bis),
            _ => return Ok(Some(*satz)),
        }
    }
    Err(uneinheitlich(
        "endet",
        offen.previous_day().unwrap_or(offen),
    ))
}

/// The calendar month `[erster, letzter]` a settlement covers.
///
/// # Errors
///
/// A month outside 1–12.
pub fn abrechnungsmonat(jahr: i16, monat: i16) -> anyhow::Result<(time::Date, time::Date)> {
    let monat = u8::try_from(monat)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .with_context(|| format!("Abrechnungsmonat {monat} liegt nicht in 1–12"))?;
    let erster = time::Date::from_calendar_date(i32::from(jahr), monat, 1)?;
    let letzter =
        time::Date::from_calendar_date(i32::from(jahr), monat, monat.length(i32::from(jahr)))?;
    Ok((erster, letzter))
}

/// Load the §§53b–54 facts in force on `billing_date` for one plant.
///
/// Only facts are read. Every deduction amount except §53c's is fixed by statute
/// and lives in `eeg_billing::aw_reductions`, so a wrong row cannot invent a
/// reduction the law does not provide for. §53c is the exception the statute
/// makes itself — it ties the cut to "die Höhe der pro Kilowattstunde gewährten
/// Stromsteuerbefreiung" — and the engine caps it at the Stromsteuer of the
/// supply year.
async fn load_aw_reductions(
    conn: &mut sqlx::PgConnection,
    tr_id: &str,
    tenant: &str,
    billing_date: time::Date,
    periode: (time::Date, time::Date),
) -> anyhow::Result<eeg_billing::aw_reductions::AwReductionContext> {
    use eeg_billing::aw_reductions::{AwReductionContext, Sect54SolarReduction};

    let regionalnachweis_ausgestellt: bool = sqlx::query_scalar(
        r"SELECT EXISTS (
            SELECT 1 FROM eeg_regionalnachweise
             WHERE tr_id = $1 AND tenant = $2
               AND effective_from <= $3
               AND COALESCE(effective_until, $4) >= $3)",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_date)
    // An open-ended record ends with the last generation a Nachweis can cover.
    .bind(eeg_billing::aw_reductions::SECT53B_LETZTER_TAG)
    .fetch_one(&mut *conn)
    .await
    .context("load §53b Regionalnachweis periods")?;

    // §53c is read over the whole period, not at `billing_date`: a figure that
    // changes inside the month has no single rate for it.
    let (von, bis) = periode;
    let sst_zeilen: Vec<(Decimal, time::Date, Option<time::Date>)> = sqlx::query_as(
        r"SELECT befreiung_ct_kwh, effective_from, effective_until
            FROM eeg_stromsteuerbefreiungen
           WHERE tr_id = $1 AND tenant = $2
             AND effective_from <= $4
             AND (effective_until IS NULL OR effective_until >= $3)
           ORDER BY effective_from",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(von)
    .bind(bis)
    .fetch_all(&mut *conn)
    .await
    .context("load §53c Stromsteuerbefreiung")?;
    let stromsteuerbefreiung_ct_kwh = sect53c_satz_fuer_periode(&sst_zeilen, von, bis)
        .map_err(|e| crate::settle::Verweigert(format!("Anlage {tr_id}: {e:#}")))?;

    // Defects of the same period are unioned: each Absatz is independent, and a
    // plant can carry more than one at once.
    let s54: Option<(bool, bool, bool, bool)> = sqlx::query_as(
        r"SELECT COALESCE(bool_or(zahlungsberechtigung_nach_18_monaten), FALSE),
                 COALESCE(bool_or(flurstueck_abweichung), FALSE),
                 COALESCE(bool_or(agri_nutzungsnachweis_fehlt), FALSE),
                 COALESCE(bool_or(landesverordnung_nicht_erfuellt), FALSE)
            FROM eeg_sect54_solar_defekte
           WHERE tr_id = $1 AND tenant = $2
             AND effective_from <= $3
             AND (effective_until IS NULL OR effective_until >= $3)",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_date)
    .fetch_optional(&mut *conn)
    .await
    .context("load §54 solar defects")?;

    // An un-grouped aggregate always returns one row, and `bool_or` over an empty
    // set is NULL — hence the COALESCE. "No matching rows" and "rows that record
    // nothing" therefore both arrive as all-false, and `is_clean` maps both to
    // no §54 context, which is the same answer either way.
    let sect54_solar = s54
        .map(|(a1, a2, a3, a4)| Sect54SolarReduction {
            zahlungsberechtigung_nach_18_monaten: a1,
            flurstueck_abweichung: a2,
            agri_nutzungsnachweis_fehlt: a3,
            landesverordnung_nicht_erfuellt: a4,
        })
        .filter(|s| !s.is_clean());

    Ok(AwReductionContext {
        regionalnachweis_ausgestellt,
        stromsteuerbefreiung_ct_kwh,
        sect54_solar,
    })
}

/// § 44b Abs. 1 EEG 2023 — whether the 45 %-Quote reaches a plant for the
/// period `[von, bis]`.
///
/// The one predicate the settlement and the `check_sect44b_quota` tool share.
/// Satz 1 reaches Strom aus Biogas above 100 kW; Satz 3 exempts a § 44 plant
/// (`biomasse.ist_guellebonusanlage`: ≥ 80 % Gülle, ≤ 150 kW, § 44 Abs. 2) in
/// every Fassung, and a Biogasanlage with a Zuschlag nach § 39 only in the
/// current one ([`eeg_billing::sect44b_quote_anwendbar`]). Which Fassung is
/// § 101 Abs. 2's answer: the one of 24.02.2025 until the approval is
/// recorded, and for good for a § 100 Abs. 37 plant.
///
/// # Errors
///
/// [`crate::settle::Verweigert`] for a period the approval falls inside.
pub fn sect44b_quote_gilt(
    erzeugungsart: &str,
    leistung_kw: Decimal,
    biomasse: Option<&eeg_billing::biomasse::BiomassSettlementData>,
    mit_zuschlag: bool,
    gebotstermin: Option<time::Date>,
    (von, bis): (time::Date, time::Date),
) -> Result<bool, crate::settle::Verweigert> {
    use eeg_billing::Sect101Abs2Fassung as F;
    let biogas = erzeugungsart == "BIOGAS";
    let sect44_anlage = biomasse.is_some_and(|b| b.ist_guellebonusanlage);
    // Only a plant the two Fassungen answer differently for turns on the
    // Fassung: without that, an approval inside the period changes nothing.
    let alt = eeg_billing::sect44b_quote_anwendbar(
        biogas,
        leistung_kw,
        sect44_anlage,
        mit_zuschlag,
        F::Vom24Februar2025,
    );
    let neu = eeg_billing::sect44b_quote_anwendbar(
        biogas,
        leistung_kw,
        sect44_anlage,
        mit_zuschlag,
        F::Geltend,
    );
    if alt == neu {
        return Ok(alt);
    }
    let fassung = eeg_billing::sect101_abs2_fassung(
        eeg_billing::SECT44B_ABS1_S3_GENEHMIGT_AB,
        von,
        bis,
        gebotstermin,
    )
    .map_err(|e| crate::settle::Verweigert(format!("§ 44b Abs. 1 Satz 3 EEG 2023: {e}")))?;
    Ok(match fassung {
        F::Geltend => neu,
        F::Vom24Februar2025 => alt,
    })
}

/// Whether a plant holds a Zuschlag — for a Biogasanlage, one „nach § 39".
fn hat_zuschlag(ausschreibungs_zuschlag_id: Option<&str>, settlement_model: &str) -> bool {
    ausschreibungs_zuschlag_id.is_some() || settlement_model == crate::models::AUSSCHREIBUNG
}

/// Select the registered tender's delivery-period rule before reading slot evidence.
#[must_use = "The period may require a split"]
pub(crate) fn biogas_slot_pricing(
    model: &str,
    fuel: &str,
    registered: bool,
    bid: Option<Date>,
    (from, to): (Date, Date),
) -> Result<bool, crate::settle::Verweigert> {
    if !registered {
        return Ok(false);
    }
    if fuel != "BIOGAS" || model != crate::models::AUSSCHREIBUNG {
        return Err(crate::settle::Verweigert(
            "§ 51b requires a registered biogas tender".into(),
        ));
    }
    if bid.is_none() && to >= eeg_billing::version::SECT51B_GENEHMIGT_AB {
        return Err(crate::settle::Verweigert(
            "Missing gebotstermin for § 51b tender".into(),
        ));
    }
    eeg_billing::version::sect51b_im_zeitraum(from, to, bid)
        .map_err(|error| crate::settle::Verweigert(format!("§ 51b: {error}")))
}

/// The awarded EEG round follows the plant when its marketing scheme changes.
pub(crate) fn settlement_bid_date(
    model: &str,
    award_id: Option<&str>,
    award_date: Option<Date>,
    award_rate: Option<Decimal>,
    bid_date: Option<Date>,
) -> Result<Option<Date>, crate::settle::Verweigert> {
    use crate::models::*;
    if !matches!(
        model,
        VERGUETUNG
            | AUSFALLVERGUETUNG
            | DIREKTVERMARKTUNG
            | AUSSCHREIBUNG
            | MIETERSTROM
            | GGV
            | FLEXIBILITAET
    ) {
        return Ok(None);
    }
    if hat_zuschlag(award_id, model) || award_date.is_some() || award_rate.is_some() {
        return bid_date.map(Some).ok_or_else(|| {
            crate::settle::Verweigert(
                eeg_billing::negativpreis::MissingTenderDate::BidDate.to_string(),
            )
        });
    }
    Ok(bid_date)
}

/// [`sect44b_quote_gilt`] for a stored plant.
///
/// # Errors
///
/// As [`sect44b_quote_gilt`].
pub fn sect44b_quote_gilt_fuer(
    anlage: &AnlageRow,
    periode: (time::Date, time::Date),
) -> Result<bool, crate::settle::Verweigert> {
    sect44b_quote_gilt(
        &anlage.erzeugungsart,
        anlage.leistung_kwp,
        derive_biomasse(anlage).as_ref(),
        hat_zuschlag(
            anlage.ausschreibungs_zuschlag_id.as_deref(),
            &anlage.settlement_model,
        ),
        anlage.gebotstermin,
        periode,
    )
}

/// Compute the §44b eligible kWh for a Biogas plant billing period.
///
/// Whether the cap reaches the plant is [`sect44b_quote_gilt`]. Excess kWh
/// receive:
/// - MarketPremium: AW = 0, Marktprämie = 0
/// - FeedInTariff: paid at EPEX Marktwert
///
/// Returns `None` when the cap does not apply to this plant.
/// Returns `Some(eligible_kwh)` = max(0, annual_quota − ytd_before_this_period).
async fn compute_biogas_sect44b_eligible(
    conn: &mut sqlx::PgConnection,
    input: &SettleInput,
) -> anyhow::Result<Option<Decimal>> {
    let is_applicable = sect44b_quote_gilt(
        &input.erzeugungsart,
        input.leistung_kwp.unwrap_or(Decimal::ZERO),
        input.biomasse.as_ref(),
        hat_zuschlag(
            input.ausschreibungs_zuschlag_id.as_deref(),
            &input.settlement_model,
        ),
        input.gebotstermin,
        abrechnungsmonat(input.billing_year, input.billing_month)?,
    )?;

    if !is_applicable {
        return Ok(None);
    }

    // Reset YTD counter when entering a new calendar year
    let ytd = if input.biogas_quota_ytd_year == Some(input.billing_year) {
        input.biogas_quota_kwh_ytd
    } else {
        // New year: reset the counter atomically before settlement
        sqlx::query(
            "UPDATE eeg_anlagen
             SET biogas_quota_kwh_ytd = 0, biogas_quota_ytd_year = $3
             WHERE tr_id = $1 AND tenant = $2",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(input.billing_year)
        .execute(&mut *conn)
        .await
        .context("reset biogas §44b YTD counter")?;
        Decimal::ZERO
    };

    let leistung_kw = input.leistung_kwp.unwrap_or(Decimal::ZERO);
    // §44b Abs. 1 i.V.m. §3 Nr. 6: the divisor is "die Summe der vollen
    // Zeitstunden des jeweiligen Kalenderjahres abzüglich der vollen Stunden vor
    // der erstmaligen Erzeugung" — not a flat 8 760. A leap year has 8 784, and a
    // plant that first generated during the year is measured against the rest of
    // it, so the flat figure under-credited every leap year and over-credited
    // every plant's first one.
    let annual_quota = eeg_billing::sect44b_jahreskontingent_kwh(
        leistung_kw,
        i32::from(input.billing_year),
        input.inbetriebnahme,
    );
    let remaining = (annual_quota - ytd).max(Decimal::ZERO);
    Ok(Some(remaining))
}

// ── Idempotent accrual of the cumulative counters ────────────────────────────

/// What one billing period contributes to the plant's running totals.
///
/// These counters (§44b quota, §51a Förderende extension, KWKG kWh limit) run
/// over the whole Förderdauer, while `POST /settle` is idempotent. Recording the
/// contribution per period is what lets a re-settle apply the difference instead
/// of the full amount a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeriodAccrual {
    /// §51a: raw negative-price quarter-hours.
    pub negative_price_qh: i64,
    /// §44b: kWh charged against the annual Biogas quota.
    pub biogas_kwh: Decimal,
    /// KWKG: kWh charged against the Zuschlag limit.
    pub kwk_kwh: Decimal,
}

impl PeriodAccrual {
    /// What still has to be applied to reach `self` from `previous`.
    #[must_use]
    pub fn delta_from(&self, previous: &Self) -> Self {
        Self {
            negative_price_qh: self.negative_price_qh - previous.negative_price_qh,
            biogas_kwh: self.biogas_kwh - previous.biogas_kwh,
            kwk_kwh: self.kwk_kwh - previous.kwk_kwh,
        }
    }

    /// `true` when nothing needs to be applied.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// The §51a quarter-hours this period has already been credited with.
async fn existing_period_qh(
    conn: &mut sqlx::PgConnection,
    tr_id: &str,
    tenant: &str,
    billing_year: i16,
    billing_month: i16,
) -> anyhow::Result<i64> {
    let qh: Option<i64> = sqlx::query_scalar(
        "SELECT negative_price_qh FROM settlement_period_accruals
          WHERE tr_id = $1 AND tenant = $2 AND billing_year = $3 AND billing_month = $4",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_year)
    .bind(billing_month)
    .fetch_optional(&mut *conn)
    .await
    .context("read prior period §51a accrual")?;
    Ok(qh.unwrap_or(0))
}

/// Record this period's contribution and return what still has to be applied.
///
/// The stored row is the period's *absolute* contribution, so the returned delta
/// is zero for an unchanged re-settle and carries only the change for a
/// correction — including a negative one when a period is re-settled lower.
async fn record_period_accrual(
    conn: &mut sqlx::PgConnection,
    tr_id: &str,
    tenant: &str,
    billing_year: i16,
    billing_month: i16,
    period: &PeriodAccrual,
) -> anyhow::Result<PeriodAccrual> {
    // The row is locked for the rest of the settlement transaction, so two
    // concurrent settles of the same period cannot both read the same baseline.
    let previous: Option<(i64, Decimal, Decimal)> = sqlx::query_as(
        "SELECT negative_price_qh, biogas_kwh, kwk_kwh
           FROM settlement_period_accruals
          WHERE tr_id = $1 AND tenant = $2
            AND billing_year = $3 AND billing_month = $4
          FOR UPDATE",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_year)
    .bind(billing_month)
    .fetch_optional(&mut *conn)
    .await
    .context("read period accrual")?;

    let previous =
        previous.map_or_else(PeriodAccrual::default, |(qh, biogas, kwk)| PeriodAccrual {
            negative_price_qh: qh,
            biogas_kwh: biogas,
            kwk_kwh: kwk,
        });

    sqlx::query(
        "INSERT INTO settlement_period_accruals
             (tr_id, tenant, billing_year, billing_month,
              negative_price_qh, biogas_kwh, kwk_kwh)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (tr_id, tenant, billing_year, billing_month) DO UPDATE
         SET negative_price_qh = EXCLUDED.negative_price_qh,
             biogas_kwh        = EXCLUDED.biogas_kwh,
             kwk_kwh           = EXCLUDED.kwk_kwh,
             updated_at        = now()",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_year)
    .bind(billing_month)
    .bind(period.negative_price_qh)
    .bind(period.biogas_kwh)
    .bind(period.kwk_kwh)
    .execute(&mut *conn)
    .await
    .context("record period accrual")?;

    Ok(period.delta_from(&previous))
}

/// Update the Biogas §44b year-to-date counter after a successful settlement.
async fn update_biogas_quota_ytd(
    conn: &mut sqlx::PgConnection,
    tr_id: &str,
    tenant: &str,
    billing_year: i16,
    kwh_settled: Decimal,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE eeg_anlagen
         SET biogas_quota_kwh_ytd  = GREATEST(biogas_quota_kwh_ytd + $4, 0),
             biogas_quota_ytd_year = $3
         WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(billing_year)
    .bind(kwh_settled)
    .execute(&mut *conn)
    .await
    .context("update biogas §44b YTD counter")?;
    Ok(())
}

// ── KWKG §§ 7, 8 — typed plant attributes ────────────────────────────────────

/// Parse the `kwk_anlagenart` column into the § 6 Abs. 1 KWKG class.
///
/// # Errors
/// A value outside the three the statute knows.
fn parse_kwk_anlagenart(s: &str) -> anyhow::Result<eeg_billing::KwkAnlagenart> {
    use eeg_billing::KwkAnlagenart as A;
    match s {
        "NEU" => Ok(A::Neu),
        "MODERNISIERT" => Ok(A::Modernisiert),
        "NACHGERUESTET" => Ok(A::Nachgeruestet),
        other => Err(anyhow::anyhow!(
            "kwk_anlagenart {other:?} is not one of NEU, MODERNISIERT, NACHGERUESTET"
        )),
    }
}

/// Parse the `kwk_verwendung` column into the § 7 Absatz that prices the plant.
///
/// The column has no default. § 7 Abs. 1 and Abs. 2 price different claims —
/// 8 down to 3,4 ct for KWK-Strom fed into a Netz der allgemeinen Versorgung,
/// 5,41 down to 1 ct for KWK-Strom that is not — and which one a plant is on is
/// a fact about the plant. A NULL column computes no § 7 rate.
fn parse_kwk_verwendung(s: &str) -> anyhow::Result<eeg_billing::KwkVerwendung> {
    use eeg_billing::KwkVerwendung as V;
    match s {
        "NETZ_DER_ALLGEMEINEN_VERSORGUNG" => Ok(V::NetzDerAllgemeinenVersorgung),
        "NICHT_EINGESPEIST_BIS100KW" => Ok(V::NichtEingespeistBis100Kw),
        "NICHT_EINGESPEIST_KUNDENANLAGE" => Ok(V::NichtEingespeistKundenanlage),
        "NICHT_EINGESPEIST_STROMKOSTENINTENSIV" => Ok(V::NichtEingespeistStromkostenintensiv),
        "NICHT_EINGESPEIST_BRANCHE_ANLAGE2" => Ok(V::NichtEingespeistBrancheAnlage2),
        other => Err(anyhow::anyhow!("kwk_verwendung {other:?} is unknown")),
    }
}

// ── §§42–44 EEG 2023 Biomass fuel composition ────────────────────────────────

/// Derive [`eeg_billing::biomasse::BiomassSettlementData`] from the typed columns
/// stored in `eeg_anlagen`.
///
/// Returns `None` when the plant is not a biomass/biogas plant
/// (`biomasse_hauptbrennstoff` is NULL), so the settlement engine skips
/// §43/§44 enforcement entirely for non-biomass plants.
///
/// ## Settlement-engine rules driven by the returned struct
///
/// - **§ 39i Abs. 1**: a plant holding a Zuschlag whose Getreide- und
///   Mais-Anteil exceeds the Höchstanteil of the calendar year has no § 19
///   Abs. 1 claim, and the settlement returns `KeinAnspruch` (EUR 0).
/// - **§ 44 EEG 2023 Güllekleinanlage**: `ist_guellebonusanlage = true` is
///   recorded in the audit position label. The Güllekleinanlage
///   `verguetungssatz_ct` must be stored at registration time (§ 44 Abs. 1:
///   22 ct up to 75 kW, 19 ct up to 150 kW, less the § 53 Abs. 1 Nr. 1
///   deduction).
///
/// ## NULL fraction semantics
///
/// NULL fractions in the DB are treated as `0.0`:
/// - `biomasse_guelle_anteil IS NULL` → 0.0 Gülle share → no bonus
/// - `biomasse_getreide_mais_anteil IS NULL` → 0.0 share → § 39i is satisfied
///
/// This is the conservative/safe direction: operators who have not yet
/// submitted fuel composition data are neither denied their claim nor granted
/// the Güllekleinanlage bonus until they do.
fn derive_biomasse(anlage: &AnlageRow) -> Option<eeg_billing::biomasse::BiomassSettlementData> {
    use eeg_billing::biomasse::BiomassBrennstoff;

    let hauptbrennstoff_str = anlage.biomasse_hauptbrennstoff.as_deref()?;

    // Parse DB string → typed enum; any unrecognised value → conservatively
    // treat as PflanzlicheBiomasse (no § 44 bonus).
    let hauptbrennstoff = match hauptbrennstoff_str {
        "GUELLE" => BiomassBrennstoff::Guelle,
        "FESTMIST" => BiomassBrennstoff::Festmist,
        "HOLZBIOMASSE" => BiomassBrennstoff::Holzbiomasse,
        "KLAERGAS" => BiomassBrennstoff::Klaergas,
        "DEPONIEGAS" => BiomassBrennstoff::Deponiegas,
        "GRUBENGAS" => BiomassBrennstoff::Grubengas,
        "BIOMETHAN_AUS_BIOMASSE" => BiomassBrennstoff::BiomethanAusBiomasse,
        // PFLANZLICHE_BIOMASSE + BIOABFALL + any unrecognised value
        _ => BiomassBrennstoff::PflanzlicheBiomasse,
    };

    // NULL fractions → 0.0 (conservative: no bonus, and § 39i is satisfied)
    let guelle_anteil = anlage
        .biomasse_guelle_anteil
        .unwrap_or(rust_decimal::Decimal::ZERO);
    let getreide_mais_anteil = anlage
        .biomasse_getreide_mais_anteil
        .unwrap_or(rust_decimal::Decimal::ZERO);

    Some(eeg_billing::biomasse::BiomassSettlementData::new(
        hauptbrennstoff,
        guelle_anteil,
        getreide_mais_anteil,
        anlage.leistung_kwp,
        // § 39i Abs. 1 conditions only a claim „durch einen Zuschlag erworben";
        // up to 2026 two of its Nummern read the Gebotstermin, two the award year, so the
        // Zuschlag needs both (`run_settlement` refuses a half-recorded one).
        anlage
            .gebotstermin
            .zip(anlage.zuschlag_datum)
            .map(|(gebotstermin, erteilt_am)| eeg_billing::Zuschlag39 {
                gebotstermin,
                erteilt_am,
            }),
    ))
}

// ── Anlage 1 Marktwert fetch ──────────────────────────────────────────

/// What a Marktwert lookup found, and how binding it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarktwertTreffer {
    /// The figure in ct/kWh.
    pub avg_ct_kwh: Decimal,
    /// Which Anlage-1 series it came from.
    pub serie: eeg_billing::Marktwertserie,
    /// `true` when it is an ÜNB running estimate rather than the published
    /// binding figure — always `false` for a Monatsmarktwert, and for the EPEX
    /// fallback of the Monatsmarktwert series, which is final.
    pub vorlaeufig: bool,
}

/// The `marktwert_preise` row a plant's Energieträger reads, under Anlage 1
/// Nr. 3.2/3.3 and 4.2/4.3 EEG 2023.
///
/// Nr. 3.3.1 and 4.3.1 give Wind an Land, Wind auf See and Solar their own
/// value — „MW Wind an Land", „MW Wind auf See", „MW Solar" and the „JW" of
/// each — the spot price weighted by that Energieträger's Online-Hochrechnung.
/// Those three are one figure per Energieträger, so a solar plant reads the
/// `SOLAR` row whatever its Bauform, and a wind plant `WIND_ONSHORE` or
/// `WIND_OFFSHORE`. Nr. 3.2 and 4.2 make the value of Wasserkraft, Deponiegas,
/// Klärgas, Grubengas, Biomasse und Geothermie the plain spot mean, which is
/// what the `DEFAULT` row and the EPEX monthly average are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarktwertReihe {
    /// Nr. 3.3 / 4.3 — only this row is the plant's Marktwert.
    Energietraegerspezifisch(&'static str),
    /// Nr. 3.2 / 4.2 — the plant's own row, else the spot mean.
    Spotmittel,
}

/// The row key of the „MW Solar"/„JW Solar" series.
pub const MARKTWERT_SOLAR: &str = "SOLAR";

impl MarktwertReihe {
    /// The series a plant of `erzeugungsart` reads.
    ///
    /// # Errors
    ///
    /// An `erzeugungsart` outside the known vocabulary, or a KWK plant, which
    /// the EEG Marktprämie does not reach.
    pub fn fuer(erzeugungsart: &str) -> anyhow::Result<Self> {
        use eeg_billing::Monatsmarktwertart as M;
        let art = eeg_billing::ErzeugungsArt::from_db_str(erzeugungsart)
            .map_err(|e| anyhow::anyhow!("Marktwert: {e}"))?;
        match M::fuer(art) {
            Some(M::WindAnLand) => Ok(Self::Energietraegerspezifisch("WIND_ONSHORE")),
            Some(M::WindAufSee) => Ok(Self::Energietraegerspezifisch("WIND_OFFSHORE")),
            Some(M::Solar) => Ok(Self::Energietraegerspezifisch(MARKTWERT_SOLAR)),
            Some(M::Spotmonatsmittel) => Ok(Self::Spotmittel),
            None => anyhow::bail!(
                "Marktwert: {erzeugungsart} hat keinen Marktwert nach Anlage 1 EEG 2023"
            ),
        }
    }
}

/// Whether `erzeugungsart` names a row a settlement reads.
///
/// A solar Bauform (`SOLAR_FREIFLAECHE`, …) is refused: „MW Solar" is one
/// figure for every Solaranlage (Anlage 1 Nr. 3.3.4), so such a row would be
/// stored and never read. `KWKG` has no Anlage 1 Marktwert.
///
/// # Errors
///
/// The refusal, naming the key to use.
pub fn marktwert_schluessel_pruefen(erzeugungsart: &str) -> anyhow::Result<()> {
    if erzeugungsart == "DEFAULT" || erzeugungsart == MARKTWERT_SOLAR {
        return Ok(());
    }
    match MarktwertReihe::fuer(erzeugungsart)? {
        MarktwertReihe::Energietraegerspezifisch(key) if key != erzeugungsart => anyhow::bail!(
            "Marktwert {erzeugungsart}: „MW Solar“ ist ein Wert für alle Solaranlagen \
             (Anlage 1 Nr. 3.3.4 EEG 2023) — unter {key} speichern"
        ),
        _ => Ok(()),
    }
}

/// Fetch the energieträgerspezifische Marktwert a plant is entitled to
/// (Anlage 1 Nr. 2–4 EEG 2023).
///
/// `serie` is the plant's, not the operator's: [`eeg_billing::marktwertserie`]
/// derives it from the Inbetriebnahme and the Zuschlag date. Asking for the
/// wrong one is how two parties settle the same month at different figures.
///
/// Lookup **within the requested series**, by [`MarktwertReihe`]:
/// - **Wind an Land, Wind auf See, Solar** (Nr. 3.3 / 4.3): their own row and
///   nothing else. The `DEFAULT` row and the EPEX monthly mean are the plain
///   spot mean, which is not their Marktwert — it overstates it in a month
///   whose generation fell in low-price hours and so underpays the Marktprämie.
/// - **Nr. 3.2 / 4.2 Energieträger**: the exact technology row, then `DEFAULT`,
///   then for the **Monatsmarktwert** only the EPEX monthly average the caller
///   passes.
/// - otherwise `None` — `PriceMissing`, which the monthly worker retries. A
///   Jahresmarktwert is an annual figure, and the monthly spot mean in its
///   place — or the other series — misprices every kWh.
///
/// # Errors
///
/// Database failures; an `erzeugungsart` with no Anlage 1 Marktwert.
pub async fn fetch_marktwert(
    conn: &mut sqlx::PgConnection,
    billing_year: i16,
    billing_month: i16,
    serie: eeg_billing::Marktwertserie,
    erzeugungsart: &str,
    epex_fallback: Option<Decimal>,
) -> anyhow::Result<Option<MarktwertTreffer>> {
    // A Jahresmarktwert has no month, so the predicate differs by series rather
    // than the value bound to it.
    let monat = match serie {
        eeg_billing::Marktwertserie::Monatsmarktwert => Some(billing_month),
        eeg_billing::Marktwertserie::Jahresmarktwert => None,
    };
    let reihe = MarktwertReihe::fuer(erzeugungsart)?;
    let (schluessel, default_zulaessig) = match reihe {
        MarktwertReihe::Energietraegerspezifisch(key) => (key, false),
        MarktwertReihe::Spotmittel => (erzeugungsart, true),
    };
    let row: Option<(Decimal, bool)> = sqlx::query_as(
        "SELECT avg_ct_kwh, vorlaeufig FROM marktwert_preise
         WHERE billing_year = $1 AND art = $2
           AND billing_month IS NOT DISTINCT FROM $3
           AND (erzeugungsart = $4 OR ($5 AND erzeugungsart = 'DEFAULT'))
         ORDER BY (erzeugungsart = $4) DESC
         LIMIT 1",
    )
    .bind(billing_year)
    .bind(serie.as_db_str())
    .bind(monat)
    .bind(schluessel)
    .bind(default_zulaessig)
    .fetch_optional(&mut *conn)
    .await
    .context("fetch Marktwert")?;

    Ok(row
        .map(|(avg_ct_kwh, vorlaeufig)| MarktwertTreffer {
            avg_ct_kwh,
            serie,
            vorlaeufig,
        })
        .or_else(|| {
            epex_fallback
                .filter(|_| {
                    default_zulaessig && serie == eeg_billing::Marktwertserie::Monatsmarktwert
                })
                .map(|avg_ct_kwh| MarktwertTreffer {
                    avg_ct_kwh,
                    serie,
                    vorlaeufig: false,
                })
        }))
}

/// The § 23b EEG 2023 rate for the month, from the plant's register facts.
///
/// # Errors
///
/// [`crate::settle::Verweigert`] when the plant has no claim, a fact is open or
/// the year's deduction is not published: the period stays open, never zero.
fn ausgefoerderte_weitergabe(
    input: &SettleInput,
    jahresmarktwert_ct: Decimal,
) -> Result<eeg_billing::Weitergabe, crate::settle::Verweigert> {
    let verweigert = |grund: String| {
        crate::settle::Verweigert(format!("Anlage {}, § 23b EEG 2023: {grund}", input.tr_id))
    };
    let fehlt = |feld: &str| verweigert(format!("{feld} is not recorded"));
    let tag = input.billing_date.ok_or_else(|| fehlt("billing_date"))?;
    eeg_billing::AusgefoerderteAnlage {
        inbetriebnahme: input
            .inbetriebnahme
            .ok_or_else(|| fehlt("inbetriebnahme"))?,
        leistung_kw: input.leistung_kwp.ok_or_else(|| fehlt("leistung_kwp"))?,
        erzeugungsart: eeg_billing::ErzeugungsArt::from_db_str(&input.erzeugungsart)
            .map_err(|e| verweigert(e.to_string()))?,
        verguetungsanspruch_ende_2020: input.verguetungsanspruch_ende_2020,
        imesys_seit: input.imesys_rollout_datum,
    }
    .weitergabe(tag, jahresmarktwert_ct)
    .map_err(|e| verweigert(e.to_string()))
}

/// Override values callers can supply to `build_settle_input`.
///
/// Fields left `None` use plant-DB or handler-default values.
#[derive(Debug, Default)]
pub struct SettleOverrides {
    /// Explicit Einspeisemenge (overrides edmd auto-fetch).
    pub einspeisemenge_kwh: Option<Decimal>,
    /// Explicit EPEX / Jahresmarktwert ct/kWh (overrides DB lookup).
    pub epex_avg_ct_kwh: Option<Decimal>,
    /// §13a EnWG curtailed kWh for this billing period.
    pub einspeisemanagement_kwh: Option<Decimal>,
    /// §51 EEG — kWh fed in during negative-spot-price intervals this period.
    ///
    /// Drives the Negativpreisregel: the anzulegender Wert for these kWh is
    /// reduced to null (§51 Abs. 1 EEG 2023), version- and threshold-aware via
    /// the engine. `None` (not `Some(0)`) means "no negative-price data supplied"
    /// and leaves the settlement unreduced.
    pub kwh_during_negative_epex: Option<Decimal>,
    /// §51a quarter-hours during negative EPEX for this period.
    pub negative_price_quarter_hours: Option<u64>,
    /// Feed-in in delivery intervals with a zero AW under § 51b.
    pub sect51b_low_price_kwh: Option<Decimal>,
    /// § 147 AO / GoBD: set when this run supersedes an earlier receipt.
    ///
    /// One field rather than a loose id and a loose reason string, because a
    /// correction without a recorded reason is not one the audit trail can use —
    /// settlement receipts are Buchungsbelege with an eight-year retention under
    /// § 147 Abs. 3 AO and have to say what was corrected and why.
    pub correction: Option<Korrektur>,
    /// Anlage 1 technology-specific Marktwert (explicit override).
    pub jahresmarktwert_ct_kwh: Option<Decimal>,
    /// §51 Abs. 3 EEG — calendar days of an unreported negative-price period,
    /// for a plant on the Ausfallvergütung. Zero when the figure is known.
    pub sect51_abs3_unreported_days: u32,
    /// §21 Abs. 1 Satz 1 Nr. 3 — how long the plant has been on the
    /// Ausfallvergütung, including this period. Drives the §52 Abs. 1 Nr. 5
    /// Höchstdauer check; read from the receipts by
    /// [`crate::pg::ausfallverguetung_nutzung`].
    pub ausfallverguetung: crate::sect52::AusfallverguetungNutzung,
    /// See [`SettleInput::gehalten`].
    pub gehalten: bool,
    /// See [`SettleInput::sect102_optin`].
    pub sect102_optin: bool,
    /// `[policy] sect52_aufrechnung = "aufrechnen"` — see
    /// [`SettleInput::sect52_aufrechnen`].
    pub sect52_aufrechnen: bool,
}

/// The plant's last day of support: the statutory end moved forward by the
/// accrued § 51a EEG 2023 extension, computed from the raw cumulative
/// quarter-hours (rounded once).
#[must_use]
pub fn effektives_foerderende(anlage: &AnlageRow) -> Option<Date> {
    let is_solar = eeg_billing::ErzeugungsArt::from_db_str(&anlage.erzeugungsart)
        .map(eeg_billing::ErzeugungsArt::is_solar)
        .unwrap_or(false);
    anlage.foerderendedatum.map(|ende| {
        eeg_billing::foerderdauer::effektives_foerderende(
            ende,
            u64::try_from(anlage.negative_price_qh_gesamt).unwrap_or(0),
            is_solar,
        )
        .unwrap_or(ende)
    })
}

/// Build a [`SettleInput`] from a plant row and a billing period.
///
/// This single function is the authoritative mapping between the plant DB record
/// and the settlement engine input. All four settlement entry points
/// (single settle, batch settle, correction settle, MCP settle) use this
/// function so that any new field is automatically threaded everywhere.
///
/// `einspeiser` is the plant's operator. The Umsatzsteuerstatus of a Gutschrift
/// is a property of the invoicing party, not of the plant, so it is read from
/// the operator record and never inferred here.
///
/// # Errors
/// Returns an error when the operator carries an Umsatzsteuerstatus this build
/// does not know. Refusing is deliberate: guessing would put two VAT rates on
/// one operator's Gutschriften.
pub fn build_settle_input(
    tenant: &str,
    anlage: &AnlageRow,
    einspeiser: &crate::pg_einspeiser::Einspeiser,
    billing_year: i16,
    billing_month: i16,
    overrides: SettleOverrides,
) -> anyhow::Result<SettleInput> {
    let billing_date = time::Date::from_calendar_date(
        billing_year as i32,
        time::Month::try_from(billing_month as u8).unwrap_or(time::Month::January),
        1,
    )
    .ok();

    let effektives_foerderende = effektives_foerderende(anlage);

    // §36h Abs. 2 EEG 2023: the Korrekturfaktor in effect for this billing period.
    // A Standortgüte re-evaluation at year 6/11/16 supersedes the initial factor.
    let wind_korrekturfaktor = match (anlage.wind_korrekturfaktor, billing_date) {
        (Some(initial), Some(bd)) => {
            let reevals: Vec<eeg_billing::wind::GuetefaktorReeval> = anlage
                .wind_guetefaktor_reevaluations
                .as_ref()
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            Some(eeg_billing::wind::korrekturfaktor_fuer_periode(
                anlage.inbetriebnahme,
                bd,
                initial,
                &reevals,
            ))
        }
        _ => anlage.wind_korrekturfaktor,
    };

    let vat_status = einspeiser.vat_status();

    Ok(SettleInput {
        tr_id: anlage.tr_id.clone(),
        tenant: tenant.to_owned(),
        malo_id: anlage.malo_id.clone(),
        billing_year,
        billing_month,
        einspeisemenge_kwh: overrides.einspeisemenge_kwh,
        epex_avg_ct_kwh: overrides.epex_avg_ct_kwh,
        settlement_model: anlage.settlement_model.clone(),
        verguetungssatz_ct: anlage.verguetungssatz_ct,
        // For a tender plant the **awarded** value is the anzulegender Wert.
        // The two columns exist so an award is never mistaken for a bilaterally
        // agreed rate, but the settlement only ever read `direktverm_aw_ct` — so a
        // plant registered with the field named after its award (`zuschlagswert_ct`,
        // which is what an operator reaches for) settled at AW = 0 and was paid
        // nothing, every month, as a `calculated` result.
        direktverm_aw_ct: if anlage.settlement_model == crate::models::AUSSCHREIBUNG {
            anlage.zuschlagswert_ct.or(anlage.direktverm_aw_ct)
        } else {
            anlage.direktverm_aw_ct
        },
        mieter_zuschlag_ct: anlage.mieter_zuschlag_ct,
        flex_praemie_ct_kwh: anlage.flex_praemie_ct_kwh,
        kwk_strom_kwh_gesamt: if anlage.settlement_model == KWKG_ZUSCHLAG {
            anlage.kwk_strom_kwh_gesamt
        } else {
            None
        },
        kwk_max_kwh: anlage
            .kwk_foerderdauer_h
            .map(|h| Decimal::from(h) * anlage.leistung_kwp),
        kwk_kwh_jahr: anlage.kwk_kwh_jahr,
        kwk_kwh_jahr_year: anlage.kwk_kwh_jahr_year,
        kwk_anlagenart: anlage.kwk_anlagenart.clone(),
        kwk_verwendung: anlage.kwk_verwendung.clone(),
        kwk_bmwk_feststellung: anlage.kwk_bmwk_feststellung,
        kwk_bimschg_genehmigung: anlage.kwk_bimschg_genehmigung,
        kwk_verbindliche_bestellung: anlage.kwk_verbindliche_bestellung,
        sanktion: None, // derived from mastr_registriert in run_settlement
        mastr_nummer: anlage.mastr_nummer.clone(),
        mastr_registriert: anlage.mastr_registriert,
        kwh_during_negative_epex: overrides.kwh_during_negative_epex,
        inbetriebnahme: Some(anlage.inbetriebnahme),
        leistung_kwp: Some(anlage.leistung_kwp),
        foerderendedatum: effektives_foerderende,
        billing_date,
        eeg_gesetz: anlage.eeg_gesetz,
        erzeugungsart: anlage.erzeugungsart.clone(),
        vat_status,
        wind_korrekturfaktor,
        sect9_erfuellung: anlage.sect9_erfuellung(),
        sect9_anlage: anlage.sect9_anlage(),
        is_biogas_sect51b: anlage.is_biogas_sect51b,
        // Left empty on purpose. §52 Abs. 1 is derived from the plant record
        // **and** the `eeg_pflichtverstoesse` register, and this function is
        // synchronous, so it cannot read the register. `run_settlement` fills the
        // field under the same transaction — the way it refreshes every other
        // running total — so a caller cannot forget to and settle a plant at
        // one month's charge for a year-old breach.
        pflichtverstoesse: Vec::new(),
        ausfallverguetung_nutzung: overrides.ausfallverguetung,
        // §36e/§37e/§39e: the award has lapsed once its date has passed.
        award_expired: matches!(
            (anlage.zuschlag_erloeschen_datum, billing_date),
            (Some(erloeschen), Some(bd)) if bd >= erloeschen
        ),
        capacity_blocks_json: anlage.capacity_blocks.clone(),
        einspeisemanagement_kwh: overrides.einspeisemanagement_kwh,
        negative_price_quarter_hours: overrides.negative_price_quarter_hours,
        sect51b_low_price_kwh: overrides.sect51b_low_price_kwh,
        ausschreibungs_zuschlag_id: anlage.ausschreibungs_zuschlag_id.clone(),
        zuschlagswert_ct: anlage.zuschlagswert_ct,
        zuschlag_datum: anlage.zuschlag_datum,
        gebotstermin: anlage.gebotstermin,
        // Anlage 1 Nr. 2 Satz 3 — a storage claim under § 19 Abs. 3b/3c moves the
        // plant onto the Jahresmarktwert whatever its Inbetriebnahmedatum.
        speicher_abgrenzungs_oder_pauschaloption: anlage.speicher_option != "KEINE",
        ist_innovationsausschreibung: anlage.ist_innovationsausschreibung,
        ist_buergerenergie: anlage.ist_buergerenergie,
        correction: overrides.correction,
        biogas_sect44b_eligible_kwh: None, // computed by run_settlement from biogas_quota_kwh_ytd
        jahresmarktwert_ct_kwh: overrides.jahresmarktwert_ct_kwh,
        biogas_quota_kwh_ytd: anlage.biogas_quota_kwh_ytd,
        biogas_quota_ytd_year: anlage.biogas_quota_ytd_year,
        imesys_rollout_datum: anlage.imesys_rollout_datum,
        pilot_wind_basis: parse_pilot_wind_basis(anlage.pilot_wind_basis.as_deref())?,
        sect51_abs3_unreported_days: overrides.sect51_abs3_unreported_days,
        verguetungsanspruch_ende_2020: anlage.verguetungsanspruch_ende_2020,
        sect102_optin: overrides.sect102_optin,
        inbetriebnahme_typ: anlage.inbetriebnahme_typ.clone(),
        // §§42–44 EEG 2023: derive biomass fuel composition from the three typed
        // DB columns. `None` for non-biomass plants.
        biomasse: derive_biomasse(anlage),
        gehalten: overrides.gehalten,
        sect52_aufrechnen: overrides.sect52_aufrechnen,
    })
}

/// The running totals [`refresh_cumulative_counters`] re-reads under the lock.
#[derive(Debug, sqlx::FromRow)]
struct LockedCounters {
    /// § 8 Abs. 1–3 KWKG — kWh already paid the Zuschlag on over the plant's life.
    kwk_strom_kwh_gesamt: Option<Decimal>,
    /// § 8 Abs. 4 KWKG — kWh already paid the Zuschlag on in `kwk_kwh_jahr_year`.
    kwk_kwh_jahr: Option<Decimal>,
    /// The calendar year `kwk_kwh_jahr` tracks.
    kwk_kwh_jahr_year: Option<i16>,
    /// §44b Abs. 1 EEG 2023 — kWh charged against this year's Biogas cap.
    biogas_quota_kwh_ytd: Decimal,
    /// The calendar year `biogas_quota_kwh_ytd` tracks.
    biogas_quota_ytd_year: Option<i16>,
    /// §51a EEG 2023 — raw negative-price quarter-hours over the Förderdauer.
    negative_price_qh_gesamt: i64,
    /// The statutory Förderende, before the §51a extension is applied to it.
    /// `None` for a plant that has none — a KWK plant, § 8 KWKG.
    foerderendedatum: Option<Date>,
}

/// Re-read the plant's cumulative counters under a row lock.
///
/// [`build_settle_input`] is pure and takes a plant row the caller fetched before
/// the settling transaction opened. Three of that row's values are running totals
/// the settlement both *reads* and *writes* — `kwk_strom_kwh_gesamt` (§8 KWKG
/// Vollbenutzungsstunden), `biogas_quota_kwh_ytd` (§44b) and
/// `negative_price_qh_gesamt` (§51a, via the effective Förderende) — so they are
/// re-read here and entitlement is never computed against a stale total.
///
/// This is the transaction's first statement, which makes it the only
/// serialisation point covering *every* settle of one plant: the receipt upsert
/// orders runs for the same month only, and a correction bypasses its partial
/// index.
///
/// A plant row that no longer exists leaves the input untouched — the settlement
/// engine decides what that means.
async fn refresh_cumulative_counters(
    conn: &mut sqlx::PgConnection,
    input: &mut SettleInput,
) -> anyhow::Result<()> {
    let row: Option<LockedCounters> = sqlx::query_as(
        "SELECT kwk_strom_kwh_gesamt, kwk_kwh_jahr, kwk_kwh_jahr_year,
                biogas_quota_kwh_ytd, biogas_quota_ytd_year,
                negative_price_qh_gesamt, foerderendedatum
           FROM eeg_anlagen
          WHERE tr_id = $1 AND tenant = $2
          FOR UPDATE",
    )
    .bind(&input.tr_id)
    .bind(&input.tenant)
    .fetch_optional(&mut *conn)
    .await
    .context("lock plant for settlement")?;

    let Some(fresh) = row else {
        return Ok(());
    };

    if input.settlement_model == KWKG_ZUSCHLAG {
        input.kwk_strom_kwh_gesamt = fresh.kwk_strom_kwh_gesamt;
        input.kwk_kwh_jahr = fresh.kwk_kwh_jahr;
        input.kwk_kwh_jahr_year = fresh.kwk_kwh_jahr_year;
    }
    input.biogas_quota_kwh_ytd = fresh.biogas_quota_kwh_ytd;
    input.biogas_quota_ytd_year = fresh.biogas_quota_ytd_year;

    // §51a: the Förderende the caller derived came from the same stale total, so
    // it is re-derived here rather than carried over.
    let is_solar = eeg_billing::ErzeugungsArt::from_db_str(&input.erzeugungsart)
        .map(eeg_billing::ErzeugungsArt::is_solar)
        .unwrap_or(false);
    input.foerderendedatum = fresh.foerderendedatum.map(|ende| {
        eeg_billing::foerderdauer::effektives_foerderende(
            ende,
            u64::try_from(fresh.negative_price_qh_gesamt).unwrap_or(0),
            is_solar,
        )
        .unwrap_or(ende)
    });

    Ok(())
}

/// Build the purchase document and its VAT and gross totals. A missing document holds the payout.
fn build_gutschrift(
    input: &SettleInput,
    vat: eeg_billing::ust::VatStatus,
    output: &eeg_billing::SettleOutput,
) -> (
    Option<serde_json::Value>,
    Option<String>,
    Option<Decimal>,
    Option<Decimal>,
) {
    use eeg_billing::gutschrift::{GutschriftHeader, settlement_to_gutschrift_with_document};

    let (year, month) = (input.billing_year, input.billing_month);
    let nummer = format!("GS-EEG-{}-{year:04}-{month:02}", input.tr_id);
    // The settled month, first to last day. A month the calendar does not have
    // leaves the period off rather than inventing one.
    let zeitraum = u8::try_from(month)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .and_then(|m| {
            let y = i32::from(year);
            let first = Date::from_calendar_date(y, m, 1).ok()?;
            let last = Date::from_calendar_date(y, m, m.length(y)).ok()?;
            Some((first, last))
        });

    let header = GutschriftHeader {
        nummer: nummer.clone(),
        titel: format!("{year:04}-{month:02}"),
        zeitraum,
        rechnungsdatum: Some(mako_fristen::heute()),
        faelligkeitsdatum: output.faelligkeitsdatum,
        // Both identifiers go out scheme-less on purpose: the tenant is a
        // BDEW/DVGW Codenummer (not every one of which is a GLN) and the
        // MaLo-ID is an 11-digit BDEW identifier with no ISO 6523 ICD at all.
        // Asserting `"0088"` would put an unverified claim into a regulated
        // document.
        aussteller: Some(input.tenant.clone()), // NB issues the Gutschrift
        empfaenger: Some(input.malo_id.clone()), // Anlagenbetreiber
        mastr_nummer: input.mastr_nummer.clone(),
    };
    // The claim exists without the number, so the payment is not held for it.
    if header.mastr_nummer_fehlt() {
        tracing::warn!(
            tr_id = %input.tr_id, gutschrift = %nummer,
            "einsd: plant has no mastr_nummer — its Gutschrift lacks the number § 26 Abs. 3 \
             EEG 2027 requires; record it through …/mastr-registrierung"
        );
    }

    match settlement_to_gutschrift_with_document(output, vat, &header) {
        Ok((rechnung, doc)) => {
            // The posted gross and its VAT must come from the same validated document.
            if let Err(e) = mako_markt::bo4e::ensure_conformant(&rechnung) {
                tracing::warn!(
                    tr_id = %input.tr_id, error = %e,
                    "einsd: assembled Gutschrift is not a valid BO4E document — \
                     settlement stored without a document"
                );
                return (None, None, None, None);
            }
            (
                serde_json::to_value(&rechnung).ok(),
                Some(nummer),
                // BT-110 and BT-112, derived once by `billing` at two
                // decimals: the cent figures the Gutschrift itself states.
                Some(doc.vat_total().to_decimal()),
                Some(doc.tax_inclusive_total().to_decimal()),
            )
        }
        Err(e) => {
            tracing::warn!(
                tr_id = %input.tr_id, error = %e,
                "einsd: Gutschrift assembly failed — settlement stored without a document"
            );
            (None, None, None, None)
        }
    }
}

/// The money-bearing columns of one settlement receipt.
///
/// Every outcome of [`run_settlement`] — a calculated period and an expired
/// award alike — writes its receipt through [`persist_receipt`], so the
/// overwrite of an initial receipt is snapshotted on every path.
struct ReceiptRow<'a> {
    einspeisemenge_kwh: Option<Decimal>,
    settlement_eur: Option<Decimal>,
    status: &'a str,
    payout_hold_reason: Option<&'static str>,
    pflichtzahlung_eur: Option<Decimal>,
    faelligkeitsdatum: Option<Date>,
    verlaengerungsanspruch_qh: i64,
    billing_days_fraction: Option<Decimal>,
    positions_json: Option<serde_json::Value>,
    rechnung_json: Option<serde_json::Value>,
    gutschrift_nummer: Option<String>,
    marktwert_vorlaeufig: bool,
}

/// The receipt a write left behind.
struct Persisted {
    id: Uuid,
    /// Its place in the period's chain, taken by this write.
    ketten_folge: i64,
}

/// Snapshot the initial receipt it is about to overwrite, then upsert `row`;
/// returns the receipt that exists afterwards and the chain position this
/// write took (`settlement_receipts_ketten_folge`).
async fn persist_receipt(
    conn: &mut sqlx::PgConnection,
    input: &SettleInput,
    row: &ReceiptRow<'_>,
) -> anyhow::Result<Persisted> {
    // Proposed id for a first settlement. An upsert that lands on the DO UPDATE
    // branch keeps the row's original id, which is what `RETURNING` yields — the
    // caller must get the id of the receipt that actually exists.
    let id = Uuid::new_v4();

    // ── § 147 AO / GoBD: snapshot the initial receipt before it is overwritten ───
    //
    // Only an **initial** settle overwrites anything: its upsert lands on the
    // partial unique index and replaces the row in place, so whatever that row
    // held has to be preserved before it is lost.
    //
    // A correction does not: it carries `is_correction = true`, misses the index
    // predicate, and is inserted *beside* the original, which stays live and
    // unchanged. Snapshotting it would copy a row nobody is about to lose, and
    // `ON CONFLICT DO NOTHING` would not dedupe the copies — the table's only
    // unique key is its own surrogate `id`.
    let snapshot_id: Option<uuid::Uuid> = if input.correction.is_some() {
        None
    } else {
        sqlx::query_scalar(
            "SELECT id FROM settlement_receipts
             WHERE tr_id = $1 AND tenant = $2
               AND billing_year = $3 AND billing_month = $4
               AND is_correction = false",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(input.billing_year)
        .bind(input.billing_month)
        .fetch_optional(&mut *conn)
        .await
        .context("check existing initial receipt")?
    };

    if let Some(original_id) = snapshot_id {
        sqlx::query(
            r"INSERT INTO settlement_receipt_history
                  (original_id, tr_id, tenant, billing_year, billing_month,
                   settlement_eur, status, settlement_data)
              SELECT id, tr_id, tenant, billing_year, billing_month,
                     settlement_eur, status,
                     to_jsonb(settlement_receipts) AS settlement_data
              FROM settlement_receipts
              WHERE id = $1
              ON CONFLICT DO NOTHING",
        )
        .bind(original_id)
        .execute(&mut *conn)
        .await
        .context("snapshot receipt before overwrite")?;
    }

    // Every money-bearing column is overwritten, not just the status: a
    // re-settle that ends at `foerderung_beendet` must not keep the old
    // `settlement_eur` and Gutschrift on the row.
    let (id, ketten_folge): (Uuid, i64) = sqlx::query_as(
        r"INSERT INTO settlement_receipts
              (id, tr_id, tenant, billing_year, billing_month,
               settlement_model, einspeisemenge_kwh, settlement_eur, status,
               pflichtzahlung_eur, faelligkeitsdatum,
               verlaengerungsanspruch_qh, billing_days_fraction, positions_json,
               is_correction, correction_of, correction_reason,
               rechnung_json, gutschrift_nummer, marktwert_vorlaeufig, payout_hold_reason)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                  $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)
          ON CONFLICT (tr_id, tenant, billing_year, billing_month) WHERE is_correction = false DO UPDATE
          SET settlement_model          = EXCLUDED.settlement_model,
              einspeisemenge_kwh        = EXCLUDED.einspeisemenge_kwh,
              settlement_eur            = EXCLUDED.settlement_eur,
              status                    = EXCLUDED.status,
              pflichtzahlung_eur        = EXCLUDED.pflichtzahlung_eur,
              marktwert_vorlaeufig      = EXCLUDED.marktwert_vorlaeufig,
              faelligkeitsdatum         = EXCLUDED.faelligkeitsdatum,
              verlaengerungsanspruch_qh = EXCLUDED.verlaengerungsanspruch_qh,
              billing_days_fraction     = EXCLUDED.billing_days_fraction,
              positions_json            = EXCLUDED.positions_json,
              is_correction             = EXCLUDED.is_correction,
              correction_of             = EXCLUDED.correction_of,
              correction_reason         = EXCLUDED.correction_reason,
              rechnung_json             = EXCLUDED.rechnung_json,
              gutschrift_nummer         = EXCLUDED.gutschrift_nummer,
              payout_hold_reason        = EXCLUDED.payout_hold_reason,
              settled_at                = now()
          RETURNING id, ketten_folge",
    )
    .bind(id)
    .bind(&input.tr_id)
    .bind(&input.tenant)
    .bind(input.billing_year)
    .bind(input.billing_month)
    .bind(&input.settlement_model)
    .bind(row.einspeisemenge_kwh)
    .bind(row.settlement_eur)
    .bind(row.status)
    .bind(row.pflichtzahlung_eur)
    .bind(row.faelligkeitsdatum)
    .bind(row.verlaengerungsanspruch_qh)
    .bind(row.billing_days_fraction)
    .bind(row.positions_json.clone())
    .bind(input.correction.is_some())
    .bind(input.correction.as_ref().and_then(|k| k.original_id))
    .bind(input.correction.as_ref().map(Korrektur::reason_text))
    .bind(row.rechnung_json.clone())
    .bind(row.gutschrift_nummer.clone())
    .bind(row.marktwert_vorlaeufig)
    .bind(row.payout_hold_reason)
    .fetch_one(&mut *conn)
    .await
    .context("persist settlement")?;
    Ok(Persisted { id, ketten_folge })
}

/// Record the period's absolute contribution to the plant's running totals
/// and apply the difference to the §44b, §51a and KWKG counters.
///
/// `status` is the receipt's stored status; it decides the KWKG plant status
/// written beside the counter.
async fn apply_period_accrual(
    conn: &mut sqlx::PgConnection,
    input: &SettleInput,
    period: &PeriodAccrual,
    status: &str,
) -> anyhow::Result<()> {
    let delta = record_period_accrual(
        &mut *conn,
        &input.tr_id,
        &input.tenant,
        input.billing_year,
        input.billing_month,
        period,
    )
    .await?;

    // ── §44b: update Biogas year-to-date production counter ──────────────────
    if delta.biogas_kwh != Decimal::ZERO {
        update_biogas_quota_ytd(
            &mut *conn,
            &input.tr_id,
            &input.tenant,
            input.billing_year,
            delta.biogas_kwh,
        )
        .await
        .context("update biogas §44b YTD")?;
    }

    // ── §51a: accrue the RAW negative-price quarter-hours on the plant ────────
    // The extension rounds up to a full calendar day (or the solar
    // Volllastviertelstunden contingent) **once over the 20-year total**, so the
    // cumulative column stores the raw lost QH — `build_settle_input` converts it
    // to the effective Förderende via `effektives_foerderende`. Accruing the
    // per-month rounded value would over-extend (each partial day rounding up).
    if delta.negative_price_qh != 0 {
        sqlx::query(
            r"UPDATE eeg_anlagen
              SET negative_price_qh_gesamt =
                      GREATEST(COALESCE(negative_price_qh_gesamt, 0) + $3, 0),
                  updated_at = now()
              WHERE tr_id = $1 AND tenant = $2",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(delta.negative_price_qh)
        .execute(&mut *conn)
        .await
        .context("accrue negative_price_qh_gesamt")?;
    }

    // ── KWKG: update accumulated kWh + auto-expire when limit reached ────────
    // Guarded on the **delta**, exactly like §44b and §51a above — not on this
    // period's new contribution, which would drop the negative delta of a month
    // corrected down to zero and go on burning the § 8 KWKG
    // Vollbenutzungsstunden against kWh the plant was never paid for.
    //
    // The status follows this settlement's outcome on the same condition, so a
    // plant parked at `foerderung_beendet` by kWh a correction has since removed
    // returns to `aktiv`.
    if input.settlement_model == KWKG_ZUSCHLAG && !delta.kwk_kwh.is_zero() {
        let new_status = if status == "foerderung_beendet" {
            "foerderung_beendet"
        } else {
            "aktiv"
        };
        // The § 8 Abs. 4 year counter is reset whenever the row still tracks an
        // earlier year: the Jahreshöchstbetrag is per Kalenderjahr, so nothing
        // carries over.
        sqlx::query(
            r"UPDATE eeg_anlagen
              SET kwk_strom_kwh_gesamt =
                      GREATEST(COALESCE(kwk_strom_kwh_gesamt, 0) + $3, 0),
                  kwk_kwh_jahr =
                      GREATEST(
                          CASE WHEN kwk_kwh_jahr_year = $5
                               THEN COALESCE(kwk_kwh_jahr, 0) ELSE 0 END + $3,
                          0),
                  kwk_kwh_jahr_year = $5,
                  status = $4,
                  updated_at = now()
              WHERE tr_id = $1 AND tenant = $2",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(delta.kwk_kwh)
        .bind(new_status)
        .bind(input.billing_year)
        .execute(&mut *conn)
        .await
        .context("update kwk_strom_kwh_gesamt")?;
    }
    Ok(())
}

pub async fn run_settlement(
    conn: &mut sqlx::PgConnection,
    input: SettleInput,
) -> anyhow::Result<SettleResult> {
    use eeg_billing::{
        AusschreibungMetadata, SettleInput as EegInput, SettlementScheme, SettlementStatus,
        TariffSource, calculate_settlement,
    };

    // Lock the plant and refresh everything that is a running total before any
    // entitlement is computed from it. This is the transaction's first statement
    // so that concurrent settlements of one plant queue here, in one order.
    // The Inbetriebnahme decides the Marktwert series (Anlage 1 Nr. 2 EEG
    // 2023), the Förderdauer and the § 51 regime. Without one there is nothing
    // to decide them from; today's date is not a stand-in.
    let Some(inbetriebnahme) = input.inbetriebnahme else {
        anyhow::bail!(
            "Anlage {}: keine Inbetriebnahme — sie bestimmt die Marktwertreihe nach Anlage 1 \
             Nr. 2 EEG 2023; ohne sie wird nicht abgerechnet",
            input.tr_id
        );
    };
    let mut input = input;
    refresh_cumulative_counters(&mut *conn, &mut input).await?;

    // The scheme is built AFTER the §54 computation so direktverm_aw_ct_effective
    // is available.

    let eeg_gesetz_enum = eeg_billing::EegGesetz::from_db_year(input.eeg_gesetz).map_err(|e| {
        anyhow::anyhow!(
            "Anlage {}: {e} — eine Fassung, die nicht tabelliert ist, wird nicht abgerechnet",
            input.tr_id
        )
    })?;

    // ── § 100 Abs. 37 / § 101 Abs. 2 EEG 2023 — inputs the Fassung turns on ──
    let periode = abrechnungsmonat(input.billing_year, input.billing_month)?;
    if biogas_slot_pricing(
        &input.settlement_model,
        &input.erzeugungsart,
        input.is_biogas_sect51b,
        input.gebotstermin,
        periode,
    )? {
        if !input
            .sect51b_low_price_kwh
            .zip(input.einspeisemenge_kwh)
            .is_some_and(|(low, total)| (Decimal::ZERO..=total).contains(&low))
        {
            return Err(crate::settle::Verweigert(
                "Missing or inconsistent § 51b feed-in and spot-price evidence".into(),
            )
            .into());
        }
        // § 51b Satz 2 displaces § 51a even on a correction to an existing receipt.
        input.negative_price_quarter_hours = Some(0);
    }
    // § 39i Abs. 1 Satz 1: a tendered Biogasanlage's Getreide-und-Mais share is
    // capped, up to 2026, by the Gebotstermin (Nr. 2, 3) or the award year
    // (Nr. 1, 4). Missing either date, or named by two Nummern at different
    // shares, the cap is not decided here. From 2027 the cap reads no date
    // (§ 100 Abs. 11 EEG 2027); the engine still needs the Zuschlag to apply it,
    // so only a share inside it settles without one.
    let sect39i_jahr = i32::from(input.billing_year);
    if input
        .biomasse
        .as_ref()
        .is_some_and(|b| b.hauptbrennstoff.ist_biogas())
        && hat_zuschlag(
            input.ausschreibungs_zuschlag_id.as_deref(),
            &input.settlement_model,
        )
    {
        match input.gebotstermin.zip(input.zuschlag_datum) {
            None if sect39i_jahr >= eeg_billing::SECT39I_EEG_2027_AB
                && input.biomasse.as_ref().is_some_and(|b| {
                    b.getreide_mais_anteil <= eeg_billing::SECT39I_HOECHSTANTEIL_EEG_2027
                }) => {}
            None => {
                return Err(crate::settle::Verweigert(format!(
                    "Anlage {}: Biogasanlage mit Zuschlag ohne gebotstermin und zuschlag_datum — \
                     § 39i Abs. 1 Satz 1 EEG begrenzt für sie den Anteil von Getreidekorn und Mais",
                    input.tr_id
                ))
                .into());
            }
            Some((gebotstermin, erteilt_am))
                if eeg_billing::sect39i_mehrdeutig(
                    eeg_billing::Zuschlag39 {
                        gebotstermin,
                        erteilt_am,
                    },
                    sect39i_jahr,
                ) =>
            {
                return Err(crate::settle::Verweigert(format!(
                    "Anlage {}: Gebotstermin {gebotstermin} und Zuschlag vom {erteilt_am} fallen \
                     unter zwei Nummern des § 39i Abs. 1 Satz 1 EEG 2023 mit verschiedenem \
                     Höchstanteil",
                    input.tr_id
                ))
                .into());
            }
            Some(_) => {}
        }
    }
    let bid_date = settlement_bid_date(
        &input.settlement_model,
        input.ausschreibungs_zuschlag_id.as_deref(),
        input.zuschlag_datum,
        input.zuschlagswert_ct,
        input.gebotstermin,
    )?;
    // § 50a Abs. 1 Satz 1: the Flexibilitätszuschlag the Fassung of the period
    // sets. A stored rate above it pays what the period does not owe.
    if input.settlement_model == crate::models::FLEXIBILITAET_ZUSCHLAG {
        let fassung = eeg_billing::sect101_abs2_fassung(
            eeg_billing::SECT50A_GENEHMIGT_AB,
            periode.0,
            periode.1,
            input.gebotstermin,
        )
        .map_err(|e| crate::settle::Verweigert(format!("Anlage {}: § 50a: {e}", input.tr_id)))?;
        let hoechstens = eeg_billing::sect50a_zuschlag_eur_kw_jahr(fassung);
        if input.verguetungssatz_ct > hoechstens {
            return Err(crate::settle::Verweigert(format!(
                "Anlage {}: Flexibilitätszuschlag {} EUR/kW/Jahr über den {hoechstens} EUR, die \
                 § 50a Abs. 1 Satz 1 EEG 2023 in der Fassung {fassung:?} für {:04}-{:02} \
                 festsetzt (§ 101 Abs. 2 Satz 2)",
                input.tr_id, input.verguetungssatz_ct, input.billing_year, input.billing_month
            ))
            .into());
        }
    }

    // ── §52 EEG 2023 Pflichtverstöße ─────────────────────────────────────────
    // EEG 2023: separate Pflichtzahlungen, Vergütung keeps flowing.
    // EEG ≤2021 via §100: the old SanktionAlt model reduces the Vergütung itself.
    //
    // The detection lives in `crate::sect52`, which is the one place plant facts
    // become violations — so a rule cannot be detected in one surface and missed
    // in another.
    // ── §52 Abs. 1 — derive from the plant row *and* the register ────────────
    //
    // Read here rather than in `build_settle_input`, which is synchronous: the
    // register carries the start date, the Abs. 3 Satz 1 Nr. 1 cure and the
    // Abs. 3 Satz 2 defect waiver, and every one of those changes the amount.
    let aufzeichnungen = list_pflichtverstoesse(&mut *conn, &input.tenant, &input.tr_id).await?;
    if let Some(anlage) = fetch_anlage_conn(&mut *conn, &input.tenant, &input.tr_id).await? {
        input.pflichtverstoesse = crate::sect52::derive_pflichtverstoesse(
            &anlage,
            &aufzeichnungen,
            crate::sect52::Sect52Context {
                billing_date: input.billing_date.unwrap_or(anlage.inbetriebnahme),
                ausfallverguetung: input.ausfallverguetung_nutzung,
            },
        );
    }

    let (sanktion, pflichtverstoss) =
        if eeg_gesetz_enum.mastr_nichtregistrierung_suspendiert_verguetung() {
            // EEG ≤2021 path: Vergütung reduced to 0 for unregistered plants.
            let sanktion = if input.mastr_registriert {
                input.sanktion
            } else {
                Some(eeg_billing::SanktionAlt::VerguetungAufNull)
            };
            (sanktion, vec![])
        } else {
            (None, input.pflichtverstoesse.clone())
        };

    // ── The eeg-billing library now auto-computes billing_days_fraction from dates ─
    // No local computation needed — pass billing_days_fraction: None and the library
    // will derive it from billing_date, inbetriebnahme, and foerderendedatum.

    // ── Erlöschen des Zuschlags: nothing left to settle ─────────────────────
    // §36e (Wind an Land) / §37e (Solar erstes Segment) / §39e (Biomasse) EEG
    // 2023. Not §35a, which is BNetzA-driven Entwertung, and not §33, which
    // excludes a bid before any award exists.
    //
    // The receipt goes through the same write as every other outcome, so a
    // receipt it overwrites is snapshotted into `settlement_receipt_history`,
    // and the period's accrual is recorded as zero: a period with no Förderung
    // consumes no §44b quota, extends no §51a Förderende and burns no KWKG
    // Vollbenutzungsstunden. Recording nothing would leave an earlier settle's
    // contribution standing in the running totals beside a receipt that pays
    // nothing.
    if input.award_expired {
        const STATUS: &str = "foerderung_beendet";
        let Persisted { id, ketten_folge } = persist_receipt(
            &mut *conn,
            &input,
            &ReceiptRow {
                einspeisemenge_kwh: input.einspeisemenge_kwh,
                settlement_eur: Some(Decimal::ZERO),
                status: STATUS,
                payout_hold_reason: None,
                pflichtzahlung_eur: None,
                faelligkeitsdatum: None,
                verlaengerungsanspruch_qh: 0,
                billing_days_fraction: None,
                positions_json: None,
                rechnung_json: None,
                gutschrift_nummer: None,
                marktwert_vorlaeufig: false,
            },
        )
        .await?;
        apply_period_accrual(&mut *conn, &input, &PeriodAccrual::default(), STATUS).await?;
        return Ok(SettleResult {
            id,
            ketten_folge,
            korrektur_von: input.correction.as_ref().and_then(|k| k.original_id),
            tr_id: input.tr_id,
            billing_year: input.billing_year,
            billing_month: input.billing_month,
            settlement_model: input.settlement_model,
            einspeisemenge_kwh: input.einspeisemenge_kwh,
            settlement_eur: Some(Decimal::ZERO),
            status: STATUS.to_owned(),
            payout_hold_reason: None,
            // Förderung ended → nothing to bill, so no Gutschrift is issued.
            gutschrift_nummer: None,
            gutschrift_steuer_eur: None,
            gutschrift_brutto_eur: None,
            // The award lapsed before the §52 derivation ran, so no claim is
            // stated here either — the receipt's own columns are cleared with it.
            pflichtzahlung_kumuliert_eur: None,
            sect52: None,
        });
    }

    // ── § 21 Abs. 1 Satz 1 Nr. 1 EEG 2023 — the claim ends at 100 kW ─────────
    //
    // The Einspeisevergütung mit gesetzlich bestimmtem anzulegenden Wert exists
    // only „für Strom aus Anlagen mit einer installierten Leistung von bis zu 100
    // Kilowatt". A larger plant left on `VERGUETUNG` is owed **nothing**: it is
    // not sanctioned — § 52 Abs. 1 Nr. 4 charges a § 10b breach, which only a
    // plant *in* Direktvermarktung can commit — and it is not paid either.
    //
    // Decided here rather than inside `calculate_settlement`, because
    // `SettlementScheme` names a *formula* while the Veräußerungsform a plant is
    // actually assigned to is register data. `settlement_model` is that fact and
    // it lives in this service.
    //
    // It is **not** an early return: § 52 Abs. 1 charges are owed to the
    // Netzbetreiber whether or not the plant has a Vergütungsanspruch, so the
    // engine still runs and only the money side is overridden below.
    //
    // `AUSFALLVERGUETUNG` is deliberately untouched: § 21 Abs. 1 Satz 1 Nr. 3
    // exists *for* plants above the threshold. A plant commissioned before
    // 2016-01-01 answers `None` and is settled as before rather than refused on a
    // threshold mako's regulatory corpus does not carry.
    let kein_anspruch = input.settlement_model == crate::models::VERGUETUNG
        && input
            .leistung_kwp
            .zip(input.inbetriebnahme)
            .and_then(|(kw, ibn)| eeg_billing::direktverm::direktvermarktungspflicht(kw, ibn))
            .unwrap_or(false);

    // ── §24 Abs. 1 EEG 2023 — deserialize CapacityBlocks from JSONB ─────────
    let capacity_blocks: Vec<eeg_billing::CapacityBlock> = input
        .capacity_blocks_json
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    // ── §§53b–54 EEG 2023 — facts that cut the anzulegender Wert ─────────────
    // Only the triggering facts are stored; the deductions are statutory and are
    // applied inside the settlement engine, which also owns the ordering against
    // the Marktprämie floor. Amounts are deliberately not read from the database.
    let aw_reductions = if let Some(bd) = input.billing_date {
        load_aw_reductions(&mut *conn, &input.tr_id, &input.tenant, bd, periode).await?
    } else {
        eeg_billing::aw_reductions::AwReductionContext::default()
    };

    // The engine receives the raw awarded AW; §54 is applied there.
    let direktverm_aw_ct_effective = input.direktverm_aw_ct;

    // ── §§ 7, 8 KWKG — Zuschlagssatz und Jahreshöchstbetrag ─────────────────
    // § 7 prices per Leistungsanteil, so a KWK plant's rate is the blended
    // Mischsatz across the bands its capacity spans, and § 7 Abs. 2 pays a
    // different, lower ladder where the KWK-Strom is not fed into a Netz der
    // allgemeinen Versorgung. § 8 Abs. 4 then caps what one calendar year may be
    // paid for, independently of the lifetime Vollbenutzungsstunden.
    let (kwk_zuschlag_ct, kwk_jahres_rest) = if input.settlement_model == KWKG_ZUSCHLAG {
        let leistung_kw = input.leistung_kwp.unwrap_or(Decimal::ZERO);
        let anlagenart = input
            .kwk_anlagenart
            .as_deref()
            .map(parse_kwk_anlagenart)
            .transpose()?
            .unwrap_or(eeg_billing::KwkAnlagenart::Neu);
        // § 7 Abs. 1 and Abs. 2 are different claims resting on different facts:
        // Abs. 1 prices KWK-Strom „der in ein Netz der allgemeinen Versorgung
        // eingespeist wird" at 8 down to 3,4 ct, Abs. 2 prices KWK-Strom that is
        // not at 5,41 down to 1 ct. Which one a plant is on is a fact about the
        // plant, not a default, so an unrecorded Verwendung computes no rate —
        // guessing Abs. 1 would pay up to eight times the Abs. 2 figure to a
        // plant that may have no Abs. 1 claim at all.
        let verwendung = input
            .kwk_verwendung
            .as_deref()
            .map(parse_kwk_verwendung)
            .transpose()?;
        // § 6 Abs. 1 Satz 1 Nr. 1 KWKG decides whether there is a claim at all,
        // before § 7 prices it — and it needs the Dauerbetrieb date to decide.
        crate::validate::kwkg_anspruch(
            &input.tr_id,
            input.inbetriebnahme,
            crate::validate::KwkLitC {
                ausschreibungszuschlag: input.ausschreibungs_zuschlag_id.is_some(),
                bimschg_genehmigung: input.kwk_bimschg_genehmigung,
                verbindliche_bestellung: input.kwk_verbindliche_bestellung,
            },
        )
        .map_err(anyhow::Error::msg)?;
        let statutory =
            verwendung
                .zip(input.inbetriebnahme)
                .and_then(|(verwendung, dauerbetrieb)| {
                    eeg_billing::kwkg::zuschlag_ct_kwh(&eeg_billing::KwkZuschlagInput {
                        kwk_leistung_kw: leistung_kw,
                        anlagenart,
                        verwendung,
                        dauerbetrieb,
                        // § 7 Abs. 1 Satz 2 pays the 0,5 ct uplift on Nr. 5 lit. a
                        // only „soweit das Bundesministerium für Wirtschaft und
                        // Energie […] dies im Bundesanzeiger veröffentlicht hat".
                        // The register records whether it did.
                        bmwk_feststellung_veroeffentlicht: input.kwk_bmwk_feststellung,
                    })
                });
        // A KWKAusV award is a figure the plant won, not a § 7 ladder value, so
        // it wins over the computation. Everything else is priced by § 7: a rate
        // seeded on the plant row is a fallback, not an award, and taking it
        // first would leave the Leistungsanteil computation unreachable for
        // every plant that carries one.
        let satz = if let Some(award) = input
            .zuschlagswert_ct
            .filter(|_| input.ausschreibungs_zuschlag_id.is_some())
        {
            award
        } else if let Some(ct) = statutory {
            ct
        } else if input.verguetungssatz_ct > Decimal::ZERO {
            tracing::warn!(
                tr_id = %input.tr_id,
                kwk_verwendung = ?input.kwk_verwendung,
                "einsd: §7 KWKG prices no rate for this plant (kwk_verwendung unrecorded, \
                 §7 Abs. 3 left to a Verordnung, or §35 Abs. 20 Satz 1 keeping it out of \
                 Nr. 5) — settling on the rate stored on the plant row"
            );
            input.verguetungssatz_ct
        } else {
            anyhow::bail!(
                "KWKG plant {}: §7 prices no Zuschlag without a kwk_verwendung, and the plant \
                 carries neither a KWKAusV Zuschlagswert nor a stored verguetungssatz_ct — \
                 settling it would pay 0 ct/kWh silently",
                input.tr_id
            );
        };
        // § 8 Abs. 4: the year's contingent less what the year has already been
        // paid for. A counter from an earlier year has no bearing on this one.
        let bereits = if input.kwk_kwh_jahr_year == Some(input.billing_year) {
            input.kwk_kwh_jahr.unwrap_or(Decimal::ZERO)
        } else {
            Decimal::ZERO
        };
        let rest =
            eeg_billing::kwkg::jahreskontingent_kwh(leistung_kw, i32::from(input.billing_year))
                .map(|kontingent| (kontingent - bereits).max(Decimal::ZERO));
        (satz, rest)
    } else {
        (input.verguetungssatz_ct, None)
    };

    // Build data-bearing SettlementScheme variant now that direktverm_aw_ct_effective is ready.
    // One token per model — the schema CHECK is the same list, so an unknown
    // value here means the schema and this match have drifted apart.
    let (mut scheme, tariff_source) = match input.settlement_model.as_str() {
        "VERGUETUNG" => (
            SettlementScheme::FeedInTariff {
                verguetungssatz_ct: input.verguetungssatz_ct,
            },
            TariffSource::Statutory,
        ),
        "AUSFALLVERGUETUNG" => (
            SettlementScheme::TemporaryFeedInTariff {
                verguetungssatz_ct: input.verguetungssatz_ct,
            },
            TariffSource::Statutory,
        ),
        "MIETERSTROM" => (
            SettlementScheme::TenantElectricity {
                verguetungssatz_ct: input.verguetungssatz_ct,
                mieter_zuschlag_ct: input.mieter_zuschlag_ct,
            },
            TariffSource::Statutory,
        ),
        "DIREKTVERMARKTUNG" => (
            SettlementScheme::MarketPremium {
                direktverm_aw_ct: direktverm_aw_ct_effective.unwrap_or(rust_decimal::Decimal::ZERO),
                wind_korrekturfaktor: input.wind_korrekturfaktor,
                wind_standort: None,
            },
            TariffSource::Statutory,
        ),
        "AUSSCHREIBUNG" => (
            SettlementScheme::MarketPremium {
                direktverm_aw_ct: direktverm_aw_ct_effective.unwrap_or(rust_decimal::Decimal::ZERO),
                wind_korrekturfaktor: input.wind_korrekturfaktor,
                wind_standort: None,
            },
            TariffSource::Auction(AusschreibungMetadata {
                is_biogas_sect51b: input.is_biogas_sect51b,
                zuschlag_id: input.ausschreibungs_zuschlag_id.clone(),
                award_ct: input.zuschlagswert_ct,
                award_date: input.zuschlag_datum,
                award_expired: input.award_expired,
                innovation_auction: input.ist_innovationsausschreibung,
                is_buergerenergie: input.ist_buergerenergie,
            }),
        ),
        "POST_EEG_SPOT" => (
            // Priced below, once the Jahresmarktwert is read.
            SettlementScheme::PostEeg { weitergabe: None },
            TariffSource::Statutory,
        ),
        "EIGENVERBRAUCH" => (SettlementScheme::Eigenverbrauch, TariffSource::Statutory),
        "KWKG_ZUSCHLAG" => (
            SettlementScheme::KwkSurcharge {
                // § 7 prices per Leistungsanteil, so the plant's rate is the
                // blended Mischsatz across the bands its capacity spans — and it
                // depends on whether the KWK-Strom is fed into a Netz der
                // allgemeinen Versorgung. A stored rate is honoured, and the
                // statutory computation fills in where none is stored.
                verguetungssatz_ct: kwk_zuschlag_ct,
                kwh_paid_gesamt: input.kwk_strom_kwh_gesamt,
                max_kwh: input.kwk_max_kwh,
                jahres_restkontingent_kwh: kwk_jahres_rest,
            },
            TariffSource::Statutory,
        ),
        "FLEXIBILITAET" => (
            SettlementScheme::FlexibilityPremium {
                verguetungssatz_ct: input.verguetungssatz_ct,
                flex_praemie_ct_kwh: input.flex_praemie_ct_kwh,
            },
            TariffSource::Statutory,
        ),
        "FLEXIBILITAET_ZUSCHLAG" => (
            SettlementScheme::FlexibilitySurcharge {
                rate_eur_per_kw_year: input.verguetungssatz_ct,
            },
            TariffSource::Statutory,
        ),
        // ── §42b EnWG Gemeinschaftliche Gebäudeversorgung ─────────────────
        // GGV plants receive EEG Einspeisevergütung from the NB like any other
        // solar plant. The settlement is against the Einspeisemessung (grid
        // feed-in) at the GGV MaLo, not per-tenant. TenantElectricity is the
        // correct scheme: Vergütungssatz = §21 EEG rate; mieter_zuschlag_ct =
        // None (no Mieterstrom surcharge for the NB→LF EEG flow).
        // The Nutzungsplan allocation among tenants is handled separately in
        // billingd (POST /api/v1/billing/ggv/{ggv_id}).
        "GGV" => (
            SettlementScheme::TenantElectricity {
                verguetungssatz_ct: input.verguetungssatz_ct,
                mieter_zuschlag_ct: input.mieter_zuschlag_ct,
            },
            TariffSource::Statutory,
        ),
        // ── §21a EEG 2023 Sonstige Direktvermarktung ─────────────────────────
        // No NB EEG payment. Records the period for settlement history.
        "SONSTIGE_DIREKTVERMARKTUNG" => (
            SettlementScheme::SonstigeDirektvermarktung,
            TariffSource::Statutory,
        ),
        // § 21 Abs. 1 Satz 1 Nr. 2: the Einspeisevergütung whose claim
        // „verringert sich in diesem Fall … auf null".
        "UNENTGELTLICHE_ABNAHME" => (
            SettlementScheme::FeedInTariff {
                verguetungssatz_ct: Decimal::ZERO,
            },
            TariffSource::Statutory,
        ),
        other => anyhow::bail!("unknown settlement_model: {other}"),
    };

    // ── §44b Abs. 1 EEG 2023 — Biogas annual 45%-cap quota ────────────────────
    // Auto-computed here when the caller did not supply an explicit eligible_kwh.
    // compute_biogas_sect44b_eligible resets the YTD counter when billing_year changed.
    let biogas_sect44b_eligible_kwh = if input.biogas_sect44b_eligible_kwh.is_some() {
        input.biogas_sect44b_eligible_kwh // caller-provided explicit override
    } else {
        compute_biogas_sect44b_eligible(&mut *conn, &input)
            .await
            .context("compute §44b Biogas quota")?
    };

    // ── Anlage 1 Nr. 2–4 EEG 2023 — the energieträgerspezifische Marktwert ───
    //
    // Which series the plant takes is Nr. 2's answer, not the operator's: a
    // plant commissioned or bezuschlagt before 01.01.2023 settles on the
    // **Monats**marktwert (Nr. 3), everything newer on the **Jahres**marktwert
    // (Nr. 4), and a Satz-1 plant claiming under the § 19 Abs. 3b/3c
    // Abgrenzungs- oder Pauschaloption moves onto Nr. 4 as well.
    //
    // Lookup: caller override → the plant's own series in `marktwert_preise`
    // ([`fetch_marktwert`]: Wind and Solar their own row only, a Nr. 3.2
    // Energieträger its row, DEFAULT, then for the Monatsmarktwert the EPEX
    // monthly mean) → `PriceMissing`. It never falls back to the *other*
    // series, and a Jahresmarktwert is never the monthly spot mean.
    //
    // § 23b EEG 2023 prices an ausgeförderte Anlage at the Jahresmarktwert
    // whatever its vintage.
    let ausgefoerdert = input.settlement_model == crate::models::POST_EEG_SPOT;
    let serie = if ausgefoerdert {
        eeg_billing::Marktwertserie::Jahresmarktwert
    } else {
        eeg_billing::marktwertserie(
            inbetriebnahme,
            input.zuschlag_datum,
            input.speicher_abgrenzungs_oder_pauschaloption,
        )
    };
    let mut marktwert_vorlaeufig = false;
    let effective_marktwert = if input.jahresmarktwert_ct_kwh.is_some() {
        input.jahresmarktwert_ct_kwh
    } else if matches!(
        input.settlement_model.as_str(),
        "DIREKTVERMARKTUNG" | "AUSSCHREIBUNG" | crate::models::POST_EEG_SPOT
    ) {
        let treffer = fetch_marktwert(
            &mut *conn,
            input.billing_year,
            input.billing_month,
            serie,
            &input.erzeugungsart,
            input.epex_avg_ct_kwh,
        )
        .await
        .context("fetch Marktwert")?;
        marktwert_vorlaeufig = treffer.is_some_and(|t| t.vorlaeufig);
        treffer.map(|t| t.avg_ct_kwh)
    } else {
        input.epex_avg_ct_kwh
    };

    if ausgefoerdert && let Some(jahresmarktwert) = effective_marktwert {
        scheme = SettlementScheme::PostEeg {
            weitergabe: Some(ausgefoerderte_weitergabe(&input, jahresmarktwert)?),
        };
    }

    // ── §51 Abs. 2 Nr. 1 — the <100 kW exemption lapses at the turn of the year ─
    // The exemption covers „Zeiträume vor dem Ablauf des Kalenderjahres, in dem
    // die Anlage mit einem intelligenten Messsystem ausgestattet wird", so it
    // runs to the end of the installation year, not to the installation day.
    let has_imesys = eeg_billing::negativpreis::imesys_befreiung_entfallen(
        input.imesys_rollout_datum,
        input.billing_date,
    );

    let output = calculate_settlement(&EegInput {
        scheme,
        tariff_source,
        gebotstermin: bid_date,
        einspeisemenge_kwh: input.einspeisemenge_kwh,
        // Anlage 1 Nr. 2–4: the plant's own Marktwert series for DV plants; EPEX for others.
        marktwert_ct_kwh: effective_marktwert,
        sanktion,
        kwh_during_negative_epex: input.kwh_during_negative_epex,
        inbetriebnahme: input.inbetriebnahme,
        leistung_kwp: input.leistung_kwp,
        foerderendedatum: input.foerderendedatum,
        billing_date: input.billing_date,
        // §24 Abs. 1 EEG 2023: pass deserialized capacity blocks
        capacity_blocks,
        pflichtverstoss,
        eeg_gesetz: eeg_gesetz_enum,
        // einsd's eeg_verguetungssaetze stores NET rates (§53 already deducted),
        // so the engine must not deduct §53 again.
        aw_is_gross: false,
        erzeugungsart: eeg_billing::ErzeugungsArt::from_db_str(&input.erzeugungsart).ok(),
        // §13a EnWG (Redispatch 2.0): curtailment compensation (NB must pay for suppressed kWh)
        einspeisemanagement_kwh: input.einspeisemanagement_kwh,
        billing_days_fraction: None, // auto-computed by eeg-billing from billing_date + dates
        // §§53b–54: statutory AW cuts, from the recorded triggering facts.
        aw_reductions,
        // §51a: pass quarter-hours for Verlängerungsanspruch computation
        negative_price_quarter_hours: input.negative_price_quarter_hours,
        sect51b_low_price_kwh: input.sect51b_low_price_kwh,
        // §44b Abs. 1 EEG 2023: computed above from annual quota tracking
        biogas_sect44b_eligible_kwh,
        // §51 Abs. 2 Nr. 1 EEG 2023: the <100 kW exemption lapses at the end of
        // the calendar year the iMSys was fitted in.
        has_imesys,
        pilot_wind_basis: input.pilot_wind_basis,
        // §51 Abs. 3 EEG: the Ausfallvergütung reporting duty.
        sect51_abs3_unreported_days: input.sect51_abs3_unreported_days,
        sect102_optin: input.sect102_optin,
        marktwert_kategorie: None,
        // § 147 AO / GoBD: the engine labels the audit positions differently for
        // a correction, so it has to be told it is one rather than inferring a
        // fresh settlement from an identical input.
        settlement_type: match &input.correction {
            Some(k) => eeg_billing::SettlementType::Correction {
                original_id: k.original_id.map(|id| id.to_string()).unwrap_or_default(),
                reason: k.reason,
            },
            None => eeg_billing::SettlementType::Initial,
        },
        // §3 EEG 2023: plant lifecycle type — drives audit labels and Förderdauer semantics
        inbetriebnahme_typ: input
            .inbetriebnahme_typ
            .as_deref()
            .and_then(|s| eeg_billing::InbetriebnahmeTyp::from_db_str(s).ok())
            .unwrap_or_default(),
        // §§ 39i, 42–44 EEG 2023: biomass fuel composition from the plant record.
        // `None` for non-biomass plants; `Some` enforces the § 39i Abs. 1
        // Getreide- und Mais-Höchstanteil and detects § 44 Güllekleinanlage
        // eligibility at every billing period.
        biomasse: input.biomasse.clone(),
    });

    // ── § 21 Abs. 1 Satz 1 Nr. 1 — override the money side, keep the § 52 side ─
    //
    // The engine priced the Einspeisevergütung because that is the formula it was
    // handed. The plant has no claim to it, so the amount is zero and the audit
    // position says why — but the Pflichtzahlung, the Fälligkeitsdatum and the
    // reduced quantity stay exactly as computed: § 52 Abs. 1 is owed to the
    // Netzbetreiber whether or not the plant is paid, and the § 51 arithmetic is
    // what a later correction (after a Veräußerungsformwechsel) starts from.
    // § 101 Abs. 2: the engine refuses a period a state-aid approval falls
    // inside (§ 51b from 18.09.2025); nothing is written for it.
    if output.status == SettlementStatus::GenehmigungImZeitraum {
        let grund = output
            .positions
            .first()
            .map_or_else(String::new, |p| p.description.clone());
        return Err(crate::settle::Verweigert(format!("Anlage {}: {grund}", input.tr_id)).into());
    }
    let mut output = output;
    if kein_anspruch && output.status == SettlementStatus::Calculated {
        output.status = SettlementStatus::KeinAnspruch;
        output.settlement_eur = Some(rust_decimal::Decimal::ZERO);
        output.positions = vec![eeg_billing::SettlePosition {
            description: format!(
                "§21 Abs. 1 Satz 1 Nr. 1 EEG 2023: kein Anspruch auf die Einspeisevergütung — \
                 installierte Leistung {} kW über 100 kW",
                input.leistung_kwp.unwrap_or_default()
            ),
            legal_basis: "§21 Abs. 1 Satz 1 Nr. 1 EEG 2023".to_owned(),
            kwh: output.eligible_kwh.unwrap_or(rust_decimal::Decimal::ZERO),
            rate_ct_kwh: rust_decimal::Decimal::ZERO,
            eur: rust_decimal::Decimal::ZERO,
        }];
        tracing::warn!(
            tr_id = %input.tr_id,
            leistung_kwp = ?input.leistung_kwp,
            "einsd: §21 Abs. 1 Satz 1 Nr. 1 — plant over 100 kW on VERGUETUNG has no claim; \
             assign a Direktvermarktung (§20) or the Ausfallvergütung (§21 Abs. 1 Satz 1 Nr. 3)"
        );
    }
    let output = output;

    let status = receipt_status(output.status);
    // § 104 Abs. 1 EEG 2027: what would be paid, or could not be computed
    // because no Fassung is tabled for the claim, is held. `gehalten` is outside
    // `SETTLED_STATUSES`, so the period is settled again once an approval
    // covers it. A period with no claim or no data keeps its own answer.
    let gehalten = input.gehalten
        && matches!(
            output.status,
            SettlementStatus::Calculated | SettlementStatus::FassungNichtTabelliert
        );
    let status = if gehalten { "gehalten" } else { status };
    let settlement_eur = output.settlement_eur;
    let effective_kwh = output.eligible_kwh;
    let pflichtzahlung_eur = output.pflichtzahlung_eur;
    let faelligkeitsdatum = output.faelligkeitsdatum;
    let verlaengerungsanspruch_qh = output.verlaengerungsanspruch_qh as i64;
    // Use the fraction actually applied by the library (may be auto-computed from dates)
    let billing_days_fraction_stored = output.billing_days_fraction_applied;
    // Serialize positions to JSONB for the § 147 AO / GoBD audit trail
    // (Buchungsbeleg, 8-year retention).
    // Each position: { description, legal_basis, kwh, rate_ct_kwh, eur }
    let positions_json = serde_json::to_value(
        output
            .positions
            .iter()
            .map(|p| {
                serde_json::json!({
                    "description": p.description,
                    "legal_basis": p.legal_basis,
                    "kwh": p.kwh.to_string(),
                    "rate_ct_kwh": p.rate_ct_kwh.to_string(),
                    "eur": p.eur.to_string()
                })
            })
            .collect::<Vec<_>>(),
    )
    .ok();

    let payable = !gehalten && settlement_eur.is_some_and(|e| !e.is_zero());
    let premium = crate::models::ist_marktpraemie(&input.settlement_model);
    let purchase = matches!(
        input.settlement_model.as_str(),
        VERGUETUNG | AUSFALLVERGUETUNG | crate::models::POST_EEG_SPOT
    );
    let compensation = input.einspeisemanagement_kwh.is_some_and(|v| !v.is_zero());
    let (rechnung_json, gutschrift_nummer, gutschrift_steuer_eur, gutschrift_brutto_eur) =
        if payable
            && purchase
            && !compensation
            && let Ok(vat) = input.vat_status
        {
            build_gutschrift(&input, vat, &output)
        } else {
            (None, None, None, None)
        };
    // BMF UStAE 2.5(4), (5), (18), pp. 51–55: a power purchase and a market
    // premium have different VAT treatment; a mixed entitlement needs evidence per part.
    let payout_hold_reason = if payable && (compensation || !(purchase || premium)) {
        Some("component_tax_review")
    } else if payable
        && purchase
        && let Err(reason) = input.vat_status
    {
        Some(reason)
    } else if payable
        && purchase
        && gutschrift_brutto_eur
            .zip(gutschrift_steuer_eur)
            .is_none_or(|(gross, tax)| {
                Some(gross - tax)
                    != settlement_eur.map(|net| billing::Rounding::HalfAwayFromZero.round(net, 2))
            })
    {
        Some("self_billing_document_invalid")
    } else {
        None
    };

    let Persisted { id, ketten_folge } = persist_receipt(
        &mut *conn,
        &input,
        &ReceiptRow {
            einspeisemenge_kwh: effective_kwh.or(input.einspeisemenge_kwh),
            settlement_eur,
            status,
            payout_hold_reason,
            pflichtzahlung_eur,
            faelligkeitsdatum,
            verlaengerungsanspruch_qh,
            billing_days_fraction: billing_days_fraction_stored,
            positions_json,
            rechnung_json: rechnung_json.clone(),
            gutschrift_nummer: gutschrift_nummer.clone(),
            marktwert_vorlaeufig,
        },
    )
    .await?;

    // ── Cumulative counters, accrued once per period ──────────────────────────
    //
    // `POST /settle` is idempotent — the receipt is an upsert — but these
    // counters are running totals over the plant's whole Förderdauer (§44b
    // quota, §51a Förderende, KWKG limit). Each period's absolute contribution
    // is recorded, and only the difference applied: re-settling a month
    // unchanged is a no-op, a correction moves the counters by what changed.
    //
    // A correction carrying no §51 figures means "unchanged", not "this period
    // had none" — writing a zero would hand back the §51a Förderende extension
    // the original settlement earned. Only an explicit figure moves the counter.
    let previous_qh = existing_period_qh(
        &mut *conn,
        &input.tr_id,
        &input.tenant,
        input.billing_year,
        input.billing_month,
    )
    .await?;
    let period = PeriodAccrual {
        negative_price_qh: match input.negative_price_quarter_hours {
            Some(qh) => i64::try_from(qh).unwrap_or(i64::MAX),
            None => previous_qh,
        },
        // §44b: only a settled period consumes quota — NoData / PriceMissing do not.
        biogas_kwh: if matches!(
            output.status,
            SettlementStatus::Calculated | SettlementStatus::FoerderungBeendet
        ) && biogas_sect44b_eligible_kwh.is_some()
        {
            effective_kwh.unwrap_or(Decimal::ZERO).max(Decimal::ZERO)
        } else {
            Decimal::ZERO
        },
        kwk_kwh: if input.settlement_model == KWKG_ZUSCHLAG {
            effective_kwh.unwrap_or(Decimal::ZERO).max(Decimal::ZERO)
        } else {
            Decimal::ZERO
        },
    };
    apply_period_accrual(&mut *conn, &input, &period, status).await?;

    // ── § 52 Abs. 6 — the month's increment, set off or owed ────────────────
    // The receipt states the running claim; only what this month adds is new.
    // A held payment or a non-§ 19 Abs. 1 scheme has nothing to set off against.
    let sect52 = match pflichtzahlung_eur {
        Some(kumuliert) => {
            let verguetung = settlement_eur
                .filter(|_| {
                    !gehalten
                        && payout_hold_reason.is_none()
                        && output.status == SettlementStatus::Calculated
                        && ist_sect19_abs1_anspruch(&input.settlement_model)
                })
                .map(|eur| billing::Rounding::HalfAwayFromZero.round(eur, 2));
            record_sect52_monat(
                &mut *conn,
                &input,
                billing::Rounding::HalfAwayFromZero.round(kumuliert, 2),
                verguetung,
            )
            .await?
        }
        None => None,
    };

    // ── H-2: derive_settlement_state and update plant record ─────────────────
    // §52 EEG 2023 state machine: drive settlement_state from compliance status.
    if let Some(bd) = input.billing_date {
        let new_settlement_state = eeg_billing::settlement_state::derive_settlement_state(
            &eeg_billing::settlement_state::SettlementStateFacts {
                mastr_registriert: input.mastr_registriert,
                sect9_erfuellung: input.sect9_erfuellung,
                sect9_anlage: input.sect9_anlage,
                foerderendedatum: input.foerderendedatum,
                billing_date: bd,
                eeg_gesetz_year: eeg_gesetz_enum.to_db_year(),
            },
        );
        // Both CTEs read the same snapshot, so `prev` yields the value from before
        // the update — the state is otherwise overwritten in place and the
        // transition that produced it becomes unrecoverable.
        let previous_state: Option<String> = sqlx::query_scalar(
            r"WITH prev AS (
                  SELECT settlement_state FROM eeg_anlagen
                  WHERE tr_id = $1 AND tenant = $2
                  FOR UPDATE
              ), upd AS (
                  UPDATE eeg_anlagen
                  SET settlement_state = $3, updated_at = now()
                  WHERE tr_id = $1 AND tenant = $2
              )
              SELECT settlement_state FROM prev",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(new_settlement_state.to_db_str())
        .fetch_optional(&mut *conn)
        .await
        .context("update settlement_state")?
        .flatten();

        // §52 EEG 2023 changes what the operator is owed, so each change of state
        // is recorded with the period that caused it rather than only its result.
        let to_state = new_settlement_state.to_db_str();
        if previous_state.as_deref() != Some(to_state) {
            sqlx::query(
                r"INSERT INTO settlement_state_transitions
                      (tr_id, tenant, from_state, to_state, effective_from, reason, notes)
                  VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(&input.tr_id)
            .bind(&input.tenant)
            .bind(previous_state.as_deref().unwrap_or("unbekannt"))
            .bind(to_state)
            .bind(bd)
            .bind("derived_at_settlement")
            .bind(format!(
                "abgeleitet bei Abrechnung {:04}-{:02}",
                input.billing_year, input.billing_month
            ))
            .execute(&mut *conn)
            .await
            .context("record settlement_state transition")?;
        }
    }

    Ok(SettleResult {
        id,
        ketten_folge,
        korrektur_von: input.correction.as_ref().and_then(|k| k.original_id),
        tr_id: input.tr_id,
        billing_year: input.billing_year,
        billing_month: input.billing_month,
        settlement_model: input.settlement_model,
        einspeisemenge_kwh: effective_kwh.or(input.einspeisemenge_kwh),
        settlement_eur,
        status: status.to_owned(),
        payout_hold_reason,
        gutschrift_nummer,
        gutschrift_steuer_eur,
        gutschrift_brutto_eur,
        pflichtzahlung_kumuliert_eur: pflichtzahlung_eur,
        sect52,
    })
}

/// The § 19 Abs. 1 EEG 2023 claims — Marktprämie, Einspeisevergütung,
/// Mieterstromzuschlag — the only ones § 52 Abs. 6 Satz 2 lets a Pflichtzahlung
/// be set off against. `GGV` is left out as the EnFG ledger leaves it out
/// (`eeg_billing::enfg::zuordnung`): it is no § 21b Abs. 1 Veräußerungsform.
fn ist_sect19_abs1_anspruch(settlement_model: &str) -> bool {
    matches!(
        settlement_model,
        crate::models::VERGUETUNG
            | crate::models::AUSFALLVERGUETUNG
            | crate::models::UNENTGELTLICHE_ABNAHME
            | crate::models::DIREKTVERMARKTUNG
            | crate::models::AUSSCHREIBUNG
            | crate::models::MIETERSTROM
    )
}

/// Record what this month adds to the plant's § 52 claim and how it is met.
///
/// The baseline is the last settled month before this one, so a re-settle of
/// the same month reaches the same increment and overwrites its row.
async fn record_sect52_monat(
    conn: &mut sqlx::PgConnection,
    input: &SettleInput,
    kumuliert: Decimal,
    verguetung_eur: Option<Decimal>,
) -> anyhow::Result<Option<crate::sect52::Sect52Monat>> {
    let vormonat: Decimal = sqlx::query_scalar(
        "SELECT anspruch_kumuliert_eur FROM eeg_sect52_monate
          WHERE tr_id = $1 AND tenant = $2
            AND (billing_year, billing_month) < ($3, $4)
          ORDER BY billing_year DESC, billing_month DESC
          LIMIT 1",
    )
    .bind(&input.tr_id)
    .bind(&input.tenant)
    .bind(input.billing_year)
    .bind(input.billing_month)
    .fetch_optional(&mut *conn)
    .await
    .context("read the last month's § 52 claim")?
    .unwrap_or(Decimal::ZERO);
    if kumuliert.is_zero() && vormonat.is_zero() {
        // No claim, and none running: nothing to record.
        sqlx::query(
            "DELETE FROM eeg_sect52_monate
              WHERE tr_id = $1 AND tenant = $2 AND billing_year = $3 AND billing_month = $4",
        )
        .bind(&input.tr_id)
        .bind(&input.tenant)
        .bind(input.billing_year)
        .bind(input.billing_month)
        .execute(&mut *conn)
        .await
        .context("clear the month's § 52 row")?;
        return Ok(None);
    }
    let m =
        crate::sect52::sect52_monat(kumuliert, vormonat, verguetung_eur, input.sect52_aufrechnen);
    sqlx::query(
        "INSERT INTO eeg_sect52_monate
             (tr_id, tenant, billing_year, billing_month,
              anspruch_kumuliert_eur, monat_eur, aufgerechnet_eur, rest_eur)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (tr_id, tenant, billing_year, billing_month) DO UPDATE
         SET anspruch_kumuliert_eur = EXCLUDED.anspruch_kumuliert_eur,
             monat_eur              = EXCLUDED.monat_eur,
             aufgerechnet_eur       = EXCLUDED.aufgerechnet_eur,
             rest_eur               = EXCLUDED.rest_eur,
             updated_at             = now()",
    )
    .bind(&input.tr_id)
    .bind(&input.tenant)
    .bind(input.billing_year)
    .bind(input.billing_month)
    .bind(m.anspruch_kumuliert_eur)
    .bind(m.monat_eur)
    .bind(m.aufgerechnet_eur)
    .bind(m.rest_eur)
    .execute(&mut *conn)
    .await
    .context("record the month's § 52 claim")?;
    Ok(Some(m))
}

/// Every `settlement_receipts.status` einsd writes — the column's `CHECK`
/// lists exactly these (`schema_code_guard`). None of them says a Gutschrift
/// was paid: the payout is accountingd's (`eeg_payout_orders`).
pub const RECEIPT_STATUSES: [&str; 10] = [
    "calculated",
    "no_data",
    "price_missing",
    "foerderung_beendet",
    "jahreskontingent_erschoepft",
    "sanctioned",
    "kein_anspruch",
    "fassung_nicht_tabelliert",
    // § 104 Abs. 1 EEG 2027: held until the state-aid approval, not paid.
    "gehalten",
    "unknown",
];

/// The stored status of a settlement outcome.
#[must_use]
pub fn receipt_status(status: eeg_billing::SettlementStatus) -> &'static str {
    match status {
        eeg_billing::SettlementStatus::Calculated => "calculated",
        eeg_billing::SettlementStatus::NoData => "no_data",
        eeg_billing::SettlementStatus::PriceMissing => "price_missing",
        eeg_billing::SettlementStatus::FoerderungBeendet => "foerderung_beendet",
        // § 8 Abs. 4 KWKG — this year's Vollbenutzungsstunden are used up and
        // the plant resumes in January. Storing it as `foerderung_beendet` would
        // retire a plant that is still owed most of its Förderung.
        eeg_billing::SettlementStatus::JahreskontingentErschoepft => "jahreskontingent_erschoepft",
        eeg_billing::SettlementStatus::Sanctioned => "sanctioned",
        eeg_billing::SettlementStatus::KeinAnspruch => "kein_anspruch",
        // §§ 53b–54 apply and no EEG Fassung is tabled for the period: nothing
        // settled, and the sweep retries it once the Fassung is tabled.
        eeg_billing::SettlementStatus::FassungNichtTabelliert => "fassung_nicht_tabelliert",
        // A variant the library adds later stores as `unknown` and does not
        // block the run.
        _ => "unknown",
    }
}

/// Statuses of a receipt that represent a settlement actually having happened
/// — each states the period's entitlement, including a legal zero. A payout
/// hold keeps the calculated amount in the receipt until its evidence is available.
///
/// `price_missing` and `no_data` are the opposite: they record that the run
/// found nothing to settle with. Treating them as settled meant a plant settled
/// too early — before the ÜNB Marktwert or the complete edmd data existed —
/// was never picked up again and simply went unpaid.
pub const SETTLED_STATUSES: [&str; 5] = [
    "calculated",
    "foerderung_beendet",
    "sanctioned",
    // §21 Abs. 1 Satz 1 Nr. 1 — the period is decided, and re-running it will
    // reach the same answer. Only a Veräußerungsformwechsel changes it, and that
    // rewrites the plant rather than the receipt.
    "kein_anspruch",
    // § 8 Abs. 4 KWKG — the calendar year's Jahreskontingent is exhausted, so
    // this month draws no Zuschlag and re-running it reaches the same answer
    // until January refills the contingent. Omitting it did not make the month
    // payable; it made every batch run and the monthly worker pick the plant up
    // again, month after month, to reach the same "nothing" — the retry-forever
    // shape, not a missed payment. A correction that frees the contingent
    // re-settles the month explicitly and does not come through this sweep.
    "jahreskontingent_erschoepft",
];

/// List all active plants that have NOT been settled for `(year, month)` yet.
///
/// Used by the batch settlement endpoint and the monthly auto-settle worker. A
/// plant whose only receipt for the period is `price_missing` or `no_data`
/// counts as unsettled and is retried.
pub async fn list_unsettled(
    pool: &PgPool,
    tenant: &str,
    year: i16,
    month: i16,
) -> anyhow::Result<Vec<AnlageRow>> {
    sqlx::query_as::<_, AnlageRow>(
        r"SELECT a.*
          FROM eeg_anlagen a
          WHERE a.tenant = $1
            AND a.status = 'aktiv'
            AND NOT EXISTS (
                SELECT 1 FROM settlement_receipts s
                WHERE s.tr_id = a.tr_id
                  AND s.tenant = a.tenant
                  AND s.billing_year = $2
                  AND s.billing_month = $3
                  AND s.status = ANY($4)
            )
          ORDER BY a.tr_id",
    )
    .bind(tenant)
    .bind(year)
    .bind(month)
    .bind(SETTLED_STATUSES.as_slice())
    .fetch_all(pool)
    .await
    .context("list_unsettled")
}

/// Every `(tr_id, year, month)` waiting for an approval (`gehalten`) or for its
/// statute (`fassung_nicht_tabelliert`), oldest first.
///
/// The worker settles each again once it can, however far back it lies: the
/// catch-up window bounds how far a *missed* month is looked for, and these are
/// not missed but waiting.
pub async fn list_gehaltene(
    pool: &PgPool,
    tenant: &str,
) -> anyhow::Result<Vec<(String, i16, i16)>> {
    sqlx::query_as(
        "SELECT tr_id, billing_year, billing_month FROM settlement_receipts
          WHERE tenant = $1 AND status IN ('gehalten', 'fassung_nicht_tabelliert')
            AND is_correction = false
          ORDER BY billing_year, billing_month, tr_id",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("list_gehaltene")
}

/// §24 EEG 2023 — Zusammenlegung: merge a child plant into a parent entity.
///
/// Sets `parent_tr_id` on the child plant and updates its status to `abgemeldet`.
/// The parent plant continues as the active entity.
///
/// ## Legal basis
///
/// §24 EEG 2023: Multiple plants at the same Netzverknüpfungspunkt may be merged
/// into a single entity ("Gesamtanlage") for the purposes of the tariff threshold
/// (§ 21 EEG 2023 power ranges).  After Zusammenlegung:
/// - The child plant's `status → abgemeldet` (historical record preserved).
/// - The parent plant assumes the combined capacity and continues settlement.
/// - `foerderendedatum` of the parent is NOT reset (unlike Repowering).
///
/// Returns `Ok(true)` if the child was found and updated, `Ok(false)` if not found.
/// Load one plant in the terms §24 Abs. 1 asks about.
async fn load_fuer_zusammenfassung(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    require_aktiv: bool,
) -> anyhow::Result<Option<eeg_billing::AnlageFuerZusammenfassung>> {
    use eeg_billing::{ErzeugungsArt, SolarMontage};

    let sql = if require_aktiv {
        "SELECT inbetriebnahme, erzeugungsart, standort_id, solar_montage,
                netzverknuepfungspunkt, biogaserzeugungsanlage_id
           FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2 AND status = 'aktiv'"
    } else {
        "SELECT inbetriebnahme, erzeugungsart, standort_id, solar_montage,
                netzverknuepfungspunkt, biogaserzeugungsanlage_id
           FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2"
    };
    let Some(row) = sqlx::query(sql)
        .bind(tr_id)
        .bind(tenant)
        .fetch_optional(pool)
        .await
        .context("fetch plant for §24 Zusammenfassung")?
    else {
        return Ok(None);
    };

    let montage = match row
        .try_get::<Option<String>, _>("solar_montage")?
        .as_deref()
    {
        Some("AN_GEBAEUDE_ODER_LAERMSCHUTZWAND") => SolarMontage::AnGebaeudeOderLaermschutzwand,
        Some("FREIFLAECHE") => SolarMontage::Freiflaeche,
        _ => SolarMontage::Sonstige,
    };
    // A NULL standort_id must not make two plants share a site, so each unknown
    // gets its own value. Fusing on ignorance moves a plant into a tariff band
    // for twenty years.
    let standort_id = row
        .try_get::<Option<String>, _>("standort_id")?
        .unwrap_or_else(|| format!("unbekannt:{tr_id}"));

    Ok(Some(eeg_billing::AnlageFuerZusammenfassung {
        inbetriebnahme: row.try_get("inbetriebnahme")?,
        art: ErzeugungsArt::from_db_str(&row.try_get::<String, _>("erzeugungsart")?)
            .unwrap_or_default(),
        standort_id,
        // Every plant einsd settles has a size-dependent §19 Abs. 1 claim; the
        // size-independent case does not reach this service.
        anspruch_leistungsabhaengig: true,
        montage,
        netzverknuepfungspunkt: row.try_get("netzverknuepfungspunkt")?,
        biogaserzeugungsanlage_id: row.try_get("biogaserzeugungsanlage_id")?,
        // Satz 5 devices are registered as ordinary plants here; a
        // Steckersolargerät below the thresholds is not settled by einsd.
        steckersolar: None,
    }))
}

pub async fn zusammenlegen(
    pool: &PgPool,
    tenant: &str,
    child_tr_id: &str,
    parent_tr_id: &str,
    combined_leistung_kwp: Option<Decimal>,
    unmittelbare_raeumliche_naehe: bool,
) -> anyhow::Result<bool> {
    let Some(child) = load_fuer_zusammenfassung(pool, tenant, child_tr_id, false).await? else {
        return Ok(false);
    };
    let Some(parent) = load_fuer_zusammenfassung(pool, tenant, parent_tr_id, true).await? else {
        anyhow::bail!("parent plant {} not found or not aktiv", parent_tr_id);
    };

    // §24 decides whether these two are one plant. Merging a pair the statute
    // keeps apart moves the survivor into a tariff band and past a tender
    // threshold it never qualified for, for the rest of its Förderdauer — and
    // nothing downstream can tell that apart from a legitimate merge.
    let verdict = eeg_billing::sind_eine_anlage(&child, &parent, unmittelbare_raeumliche_naehe);
    if !verdict.gelten_als_eine_anlage {
        anyhow::bail!(
            "§24 Abs. 1 EEG 2023 does not treat {child_tr_id} and {parent_tr_id} as one plant: {:?}",
            verdict.grund
        );
    }

    // Both writes commit together. Run apart, a failure between them would leave
    // the child deregistered — it stops settling immediately — while the parent
    // kept the smaller capacity, so the merged plant would be billed in the wrong
    // tariff band with no record of why.
    let mut tx = pool.begin().await.context("begin Zusammenlegung")?;

    // Mark child as merged (preserves history, stops future settlements).
    sqlx::query(
        "UPDATE eeg_anlagen SET status = 'abgemeldet', parent_tr_id = $3, updated_at = now()
         WHERE tr_id = $1 AND tenant = $2 AND status = 'aktiv'",
    )
    .bind(child_tr_id)
    .bind(tenant)
    .bind(parent_tr_id)
    .execute(&mut *tx)
    .await
    .context("mark child abgemeldet for Zusammenlegung")?;

    // Optionally update parent's combined capacity.
    if let Some(combined_kwp) = combined_leistung_kwp {
        sqlx::query(
            "UPDATE eeg_anlagen SET leistung_kwp = $3, updated_at = now()
             WHERE tr_id = $1 AND tenant = $2",
        )
        .bind(parent_tr_id)
        .bind(tenant)
        .bind(combined_kwp)
        .execute(&mut *tx)
        .await
        .context("update parent leistung_kwp for Zusammenlegung")?;
    }

    tx.commit().await.context("commit Zusammenlegung")?;
    Ok(true)
}

/// How long the plant has been on the Ausfallvergütung, up to and including
/// `(billing_year, billing_month)`.
///
/// §21 Abs. 1 Satz 1 Nr. 3 EEG caps it at three consecutive calendar months and
/// six calendar months per calendar year; §52 Abs. 1 Nr. 5 charges 10 €/kW per
/// month for exceeding either. Both counts come from the receipts, because they
/// are what records that the plant actually drew the Ausfallvergütung in a month
/// rather than merely being configured for it.
///
/// The current period counts even before its receipt exists — the cap is on the
/// Inanspruchnahme, and the month being settled is one.
///
/// # Errors
/// Propagates the query error.
pub async fn ausfallverguetung_nutzung(
    conn: &mut sqlx::PgConnection,
    tr_id: &str,
    tenant: &str,
    billing_year: i16,
    billing_month: i16,
) -> anyhow::Result<crate::sect52::AusfallverguetungNutzung> {
    let monate: Vec<(i16, i16)> = sqlx::query_as(
        r"SELECT billing_year, billing_month
            FROM settlement_receipts
           WHERE tr_id = $1 AND tenant = $2
             AND settlement_model = $3
             AND status = 'calculated'
             AND (billing_year, billing_month) < ($4, $5)
           ORDER BY billing_year DESC, billing_month DESC
           LIMIT 24",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(crate::models::AUSFALLVERGUETUNG)
    .bind(billing_year)
    .bind(billing_month)
    .fetch_all(&mut *conn)
    .await
    .context("read Ausfallvergütung history")?;

    // Walk backwards from the month before this one; the run ends at the first gap.
    let mut monate_am_stueck = 1;
    let (mut y, mut m) = (billing_year, billing_month);
    for (ry, rm) in &monate {
        let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
        if (*ry, *rm) != (py, pm) {
            break;
        }
        monate_am_stueck += 1;
        (y, m) = (py, pm);
    }

    let monate_im_jahr =
        1 + u32::try_from(monate.iter().filter(|(ry, _)| *ry == billing_year).count())
            .unwrap_or(u32::MAX);

    Ok(crate::sect52::AusfallverguetungNutzung {
        monate_am_stueck,
        monate_im_jahr,
    })
}

/// One settlement receipt as the history lists it: an original and the
/// correction that superseded it are two rows for one month, told apart by
/// `is_correction` / `correction_of` — without them the history reads as a
/// double payment.
#[derive(Debug, Serialize, sqlx::FromRow, schemars::JsonSchema, utoipa::ToSchema)]
pub struct SettlementReceipt {
    #[schemars(with = "String", extend("format" = "uuid"))]
    #[schema(value_type = String, format = Uuid)]
    pub id: Uuid,
    pub tr_id: String,
    pub billing_year: i16,
    pub billing_month: i16,
    pub settlement_model: String,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub einspeisemenge_kwh: Option<Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    #[schema(value_type = Option<String>, format = "decimal")]
    pub settlement_eur: Option<Decimal>,
    /// `calculated`, `price_missing`, `no_data`, `error`, `foerderung_beendet`,
    /// `jahreskontingent_erschoepft`, `sanctioned`, `kein_anspruch`, `unknown`
    /// or `gehalten` — a stable code, worded by the reader's catalogue.
    pub status: String,
    /// Why a settlement that paid nothing did not — the developer text beside
    /// `status`.
    pub error_detail: Option<String>,
    /// A tax or document evidence code that holds automatic payment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_hold_reason: Option<String>,
    /// § 26 Abs. 1 EEG 2023: the payment's due date.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    #[schema(value_type = Option<String>, format = Date)]
    pub faelligkeitsdatum: Option<Date>,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    #[schema(value_type = String, format = DateTime)]
    pub settled_at: OffsetDateTime,
    pub gutschrift_nummer: Option<String>,
    pub is_correction: bool,
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    #[schema(value_type = Option<String>, format = Uuid)]
    pub correction_of: Option<Uuid>,
    pub correction_reason: Option<String>,
    /// Immutable rated-charge@1 lines issued against this receipt, in booking order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rated_charges: Vec<serde_json::Value>,
}

pub async fn list_settlement_receipts(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    year: Option<i16>,
    month: Option<i16>,
    limit: i64,
) -> anyhow::Result<Vec<SettlementReceipt>> {
    // `$3 IS NULL OR billing_year = $3` rather than a built-up WHERE clause:
    // the two columns are the leading pair of the receipts index and both
    // filters are optional, so one prepared statement serves all four
    // combinations without concatenating SQL.
    sqlx::query_as::<_, SettlementReceipt>(
        r"SELECT id, tr_id, billing_year, billing_month, settlement_model,
                 einspeisemenge_kwh, settlement_eur, status, error_detail, payout_hold_reason, faelligkeitsdatum,
                 settled_at, gutschrift_nummer, is_correction, correction_of, correction_reason,
                 ARRAY(SELECT d.doc FROM feed_in_ratings r,
                                  jsonb_array_elements(r.documents) WITH ORDINALITY AS d(doc, ord)
                       WHERE r.tenant = s.tenant AND r.receipt_id = s.id
                       ORDER BY r.receipt_sequence, d.ord) AS rated_charges
          FROM settlement_receipts s
          WHERE tr_id = $1 AND tenant = $2
            AND ($3::smallint IS NULL OR billing_year  = $3)
            AND ($4::smallint IS NULL OR billing_month = $4)
          ORDER BY billing_year DESC, billing_month DESC, settled_at DESC
          LIMIT $5",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(year)
    .bind(month)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_settlement_receipts")
}

// ── EPEX monthly prices ───────────────────────────────────────────────────────

/// Look up the statutory net Vergütungssatz for a technology, size band,
/// Vergütungsform and **Inbetriebnahmedatum**.
///
/// `verguetungsform` is **not** optional. Überschuss- and Volleinspeisung rates
/// for the same band and window differ by the § 48 Abs. 2a uplift — 8,11 vs.
/// 12,86 ct/kWh for a ≤ 10 kWp roof plant commissioned in the 1 February 2024
/// window — so omitting it would leave the choice to row order.
///
/// Band bounds are **inclusive at the top**: every Staffel in the EEG reads „bis
/// einschließlich einer Leistung von X", so a plant of exactly 10 kWp is a
/// § 48 Abs. 2 Nr. 1 plant and not a Nr. 2 one. The lowest band that still
/// covers the capacity therefore wins.
pub async fn lookup_verguetungssatz(
    pool: &PgPool,
    erzeugungsart: &str,
    verguetungsform: &str,
    leistung_kwp: Decimal,
    inbetriebnahme: &str,
) -> anyhow::Result<Option<Decimal>> {
    use time::format_description::well_known::Iso8601;
    let date = Date::parse(inbetriebnahme, &Iso8601::DEFAULT)
        .context("parse inbetriebnahme for lookup")?;

    let row = sqlx::query(
        r"SELECT verguetungssatz_ct
          FROM eeg_verguetungssaetze
          WHERE erzeugungsart   = $1
            AND verguetungsform = $2
            AND leistung_min_kwp <= $3
            AND (leistung_max_kwp IS NULL OR leistung_max_kwp >= $3)
            AND billing_start <= $4
            AND (billing_end IS NULL OR billing_end >= $4)
          ORDER BY billing_start DESC, leistung_min_kwp ASC
          LIMIT 1",
    )
    .bind(erzeugungsart)
    .bind(verguetungsform)
    .bind(leistung_kwp)
    .bind(date)
    .fetch_optional(pool)
    .await
    .context("lookup_verguetungssatz")?;

    Ok(row.and_then(|r| r.try_get::<Decimal, _>("verguetungssatz_ct").ok()))
}

/// Upsert a technology-specific Jahresmarktwert price (Anlage 1 Nr. 3/4 EEG 2023).
///
/// `erzeugungsart` must match a value from `eeg_anlagen.erzeugungsart` (e.g. `WIND_ONSHORE`,
/// `SOLAR_AUFDACH`) or the special value `DEFAULT` for the generic fallback row.
/// Published by ÜNB at netztransparenz.de.
/// One ÜNB Marktwert row, as a caller states it.
#[derive(Debug, Clone, Copy)]
pub struct MarktwertImport<'a> {
    /// Calendar year the figure belongs to.
    pub year: i16,
    /// Anlage 1 Nr. 3 or Nr. 4.
    pub serie: eeg_billing::Marktwertserie,
    /// The month, for a Monatsmarktwert; `None` for a Jahresmarktwert.
    pub month: Option<i16>,
    /// The Energieträger's row: `SOLAR`, `WIND_ONSHORE`, `WIND_OFFSHORE`, a
    /// Nr. 3.2 technology, or `DEFAULT` for the spot mean
    /// ([`marktwert_schluessel_pruefen`]).
    pub erzeugungsart: &'a str,
    /// The figure in ct/kWh.
    pub avg_ct_kwh: Decimal,
    /// An ÜNB running estimate rather than the published binding figure.
    pub vorlaeufig: bool,
    /// Where it came from, for the audit trail.
    pub source: &'a str,
}

/// Store or replace one ÜNB Marktwert.
///
/// # Errors
///
/// Database failures, including the `art`/`billing_month` consistency CHECK.
pub async fn upsert_marktwert(pool: &PgPool, mw: MarktwertImport<'_>) -> anyhow::Result<()> {
    let MarktwertImport {
        year,
        serie,
        month,
        erzeugungsart,
        avg_ct_kwh,
        vorlaeufig,
        source,
    } = mw;
    marktwert_schluessel_pruefen(erzeugungsart)?;
    // A Monatsmarktwert is final when it is published; only the Jahresmarktwert
    // has a running estimate. The CHECK enforces it too — this keeps the caller
    // from having to know.
    let vorlaeufig = vorlaeufig && serie == eeg_billing::Marktwertserie::Jahresmarktwert;
    sqlx::query(
        r"INSERT INTO marktwert_preise
            (billing_year, art, billing_month, erzeugungsart, avg_ct_kwh, vorlaeufig, source)
          VALUES ($1, $2, $3, $4, $5, $6, $7)
          ON CONFLICT (billing_year, art, erzeugungsart, COALESCE(billing_month, 0)) DO UPDATE
          SET avg_ct_kwh   = EXCLUDED.avg_ct_kwh,
              vorlaeufig   = EXCLUDED.vorlaeufig,
              source       = EXCLUDED.source,
              imported_at  = now()",
    )
    .bind(year)
    .bind(serie.as_db_str())
    .bind(month)
    .bind(erzeugungsart)
    .bind(avg_ct_kwh)
    .bind(vorlaeufig)
    .bind(source)
    .execute(pool)
    .await
    .context("upsert_marktwert")?;
    Ok(())
}

/// Fetch one stored Marktwert (exact technology match only — no `DEFAULT`
/// fallback, because this answers „what did we import", not „what applies").
///
/// # Errors
///
/// Database failures.
pub async fn fetch_marktwert_single(
    pool: &PgPool,
    year: i16,
    serie: eeg_billing::Marktwertserie,
    month: Option<i16>,
    erzeugungsart: &str,
) -> anyhow::Result<Option<(Decimal, bool)>> {
    sqlx::query_as(
        "SELECT avg_ct_kwh, vorlaeufig FROM marktwert_preise
          WHERE billing_year = $1 AND art = $2
            AND billing_month IS NOT DISTINCT FROM $3
            AND erzeugungsart = $4",
    )
    .bind(year)
    .bind(serie.as_db_str())
    .bind(month)
    .bind(erzeugungsart)
    .fetch_optional(pool)
    .await
    .context("fetch_marktwert_single")
}

/// Every settled period computed on a **provisional** Jahresmarktwert.
///
/// Anlage 1 Nr. 2 Satz 2 EEG 2023 prices a post-2023 plant's Marktprämie from
/// the Jahresmarktwert, and the binding figure exists only once the year is
/// over. A month settled before that is correct as far as it could be and wrong
/// as soon as the ÜNB publish — this is the list of what to recompute, which
/// `POST /api/v1/anlagen/{tr_id}/settlements/{year}/{month}/correction` then
/// does, one plant at a time.
///
/// # Errors
///
/// Database failures.
pub async fn list_marktwert_nachbewertung(
    pool: &PgPool,
    tenant: &str,
    year: i16,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let rows = sqlx::query(
        r"SELECT tr_id, billing_month, settlement_model, settlement_eur
          FROM settlement_receipts
          WHERE tenant = $1 AND billing_year = $2
            AND marktwert_vorlaeufig
            AND is_correction = false
          ORDER BY tr_id, billing_month",
    )
    .bind(tenant)
    .bind(year)
    .fetch_all(pool)
    .await
    .context("list_marktwert_nachbewertung")?;
    use sqlx::Row as _;
    Ok(rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "tr_id": r.get::<String, _>("tr_id"),
                "billing_month": r.get::<i16, _>("billing_month"),
                "settlement_model": r.get::<String, _>("settlement_model"),
                "settlement_eur": r.get::<Option<Decimal>, _>("settlement_eur"),
            })
        })
        .collect())
}

pub async fn upsert_epex_price(
    pool: &PgPool,
    year: i16,
    month: i16,
    avg_ct_kwh: Decimal,
    source: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        r"INSERT INTO epex_monthly_prices (billing_year, billing_month, avg_ct_kwh, source)
          VALUES ($1, $2, $3, $4)
          ON CONFLICT (billing_year, billing_month) DO UPDATE
          SET avg_ct_kwh = EXCLUDED.avg_ct_kwh,
              source     = EXCLUDED.source,
              imported_at = now()",
    )
    .bind(year)
    .bind(month)
    .bind(avg_ct_kwh)
    .bind(source)
    .execute(pool)
    .await
    .context("upsert_epex_price")?;
    Ok(())
}

pub async fn fetch_epex_price(
    pool: &PgPool,
    year: i16,
    month: i16,
) -> anyhow::Result<Option<Decimal>> {
    let row = sqlx::query(
        "SELECT avg_ct_kwh FROM epex_monthly_prices WHERE billing_year = $1 AND billing_month = $2",
    )
    .bind(year)
    .bind(month)
    .fetch_optional(pool)
    .await
    .context("fetch_epex_price")?;
    Ok(row.and_then(|r| r.try_get::<Decimal, _>("avg_ct_kwh").ok()))
}

// ── EPEX Spot per-interval prices (§51 Negativpreisregel) ────────────────────

/// One EPEX day-ahead spot price interval.
#[derive(Debug, Clone)]
pub struct SpotPrice {
    pub delivery_start: time::OffsetDateTime,
    pub resolution_min: i16,
    pub price_ct_kwh: Decimal,
}

/// Bulk-upsert spot prices (one billing month is ~2 976 quarter-hours).
///
/// # Errors
/// Propagates the batched insert error.
pub async fn upsert_spot_prices(
    pool: &PgPool,
    prices: &[SpotPrice],
    source: &str,
) -> anyhow::Result<u64> {
    if prices.is_empty() {
        return Ok(0);
    }
    let starts: Vec<time::OffsetDateTime> = prices.iter().map(|p| p.delivery_start).collect();
    let res: Vec<i16> = prices.iter().map(|p| p.resolution_min).collect();
    let cts: Vec<Decimal> = prices.iter().map(|p| p.price_ct_kwh).collect();
    let n = sqlx::query(
        r"INSERT INTO epex_spot_prices (delivery_start, resolution_min, price_ct_kwh, source)
          SELECT * FROM UNNEST($1::timestamptz[], $2::smallint[], $3::numeric[]) AS t(s, r, c),
                       LATERAL (SELECT $4::text) AS src(source)
          ON CONFLICT (delivery_start) DO UPDATE
          SET resolution_min = EXCLUDED.resolution_min,
              price_ct_kwh   = EXCLUDED.price_ct_kwh,
              source         = EXCLUDED.source,
              imported_at    = now()",
    )
    .bind(&starts)
    .bind(&res)
    .bind(&cts)
    .bind(source)
    .execute(pool)
    .await
    .context("upsert_spot_prices")?
    .rows_affected();
    Ok(n)
}

/// Calendar days (German local time) touched by an uninterrupted negative-price
/// period in `[from, to)`.
///
/// §51 Abs. 3 EEG reduces an Ausfallvergütung claim by 5 % for each calendar day
/// on which such a period fell "ganz oder teilweise", so a run that straddles
/// midnight counts both days.
///
/// # Errors
/// Propagates the query error.
pub async fn negative_price_calendar_days(
    pool: &PgPool,
    from: time::OffsetDateTime,
    to: time::OffsetDateTime,
) -> anyhow::Result<u32> {
    let spot = fetch_spot_prices(pool, from, to).await?;
    let tage: std::collections::BTreeSet<time::Date> = spot
        .iter()
        .filter(|(_, price)| price.is_sign_negative())
        .map(|(t, _)| mako_fristen::berlin_date(*t))
        .collect();
    Ok(u32::try_from(tage.len()).unwrap_or(u32::MAX))
}

/// Expand stored prices to ordered quarters in the half-open delivery window.
/// # Errors
/// Propagates the query error.
pub async fn fetch_spot_prices(
    pool: &PgPool,
    from: time::OffsetDateTime,
    to: time::OffsetDateTime,
) -> anyhow::Result<Vec<(time::OffsetDateTime, Decimal)>> {
    sqlx::query_as(
        r"SELECT q.start, p.price_ct_kwh
          FROM epex_spot_prices p
          CROSS JOIN LATERAL generate_series(p.delivery_start,
              p.delivery_start + (p.resolution_min - 15) * interval '1 minute',
              interval '15 minutes') AS q(start)
          WHERE p.delivery_start > $1::timestamptz - interval '1 hour' AND p.delivery_start < $2
            AND q.start >= $1 AND q.start < $2
          ORDER BY q.start",
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .context("fetch_spot_prices")
}

// ── §36h Abs. 2 EEG 2023 — Wind Standortgüte re-evaluation ───────────────────

/// Record a §36h Abs. 2 Standortgüte re-evaluation (year 6/11/16) on a wind plant.
///
/// Upserts the re-evaluation into `wind_guetefaktor_reevaluations` (replacing any
/// entry for the same effective year) and reports whether it triggers a
/// reconciliation of the reviewed five-year period (§36h Abs. 2 Satz 2: the
/// recomputed Gütefaktor deviates > 2 pp from the previous one). The effective
/// Korrekturfaktor per billing period is then derived by `build_settle_input`.
///
/// Returns `None` when the plant does not exist, else
/// `Some((reconciliation_required, previous_guetefaktor))`.
///
/// # Errors
/// Propagates query/serialisation errors.
pub async fn record_wind_reevaluation(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    wirksam_ab_jahr: i16,
    guetefaktor: Decimal,
    korrekturfaktor: Option<Decimal>,
) -> anyhow::Result<Option<(bool, Option<Decimal>)>> {
    let Some(row) = sqlx::query(
        "SELECT wind_guetegrad, wind_guetefaktor_reevaluations
           FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(tr_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("load wind re-evaluation state")?
    else {
        return Ok(None);
    };

    let guetegrad: Option<Decimal> = row.try_get("wind_guetegrad").ok();
    let existing: serde_json::Value = row
        .try_get("wind_guetefaktor_reevaluations")
        .unwrap_or_else(|_| serde_json::json!([]));
    let mut reevals: Vec<eeg_billing::wind::GuetefaktorReeval> =
        serde_json::from_value(existing).unwrap_or_default();

    // The previous Gütefaktor is the latest prior re-evaluation, else the initial
    // Standortgütegrad measured at commissioning.
    let previous_gf = reevals
        .iter()
        .max_by_key(|r| r.wirksam_ab_jahr)
        .map(|r| r.guetefaktor)
        .or(guetegrad);
    let reconciliation = previous_gf
        .is_some_and(|p| eeg_billing::wind::reevaluation_requires_reconciliation(p, guetefaktor));

    // Upsert: one entry per effective year.
    let jahr = u8::try_from(wirksam_ab_jahr).unwrap_or(0);
    reevals.retain(|r| r.wirksam_ab_jahr != jahr);
    // §36h Abs. 3 Nr. 2: the Netzbetreiber settles on the Gutachten's factor.
    // Südregion is not modelled here, so the fallback takes the Nr. 3 floor.
    reevals.push(eeg_billing::wind::GuetefaktorReeval {
        wirksam_ab_jahr: jahr,
        guetefaktor,
        korrekturfaktor: korrekturfaktor.unwrap_or_else(|| {
            eeg_billing::wind::korrekturfaktor_fuer_guetefaktor(guetefaktor, false)
        }),
    });
    let json = serde_json::to_value(&reevals).context("serialise re-evaluations")?;

    sqlx::query(
        "UPDATE eeg_anlagen SET wind_guetefaktor_reevaluations = $3, updated_at = now()
           WHERE tr_id = $1 AND tenant = $2",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(json)
    .execute(pool)
    .await
    .context("update wind re-evaluations")?;

    Ok(Some((reconciliation, previous_gf)))
}

// ── Jahresabrechnung ─────────────────────────────────────────────────────────

/// Annual reconciliation over one plant's monthly settlements.
///
/// Derived from `settlement_receipts` rather than recomputed: the monthly runs
/// are what created the payment obligation, so a statement that recalculated
/// from scratch could disagree with what was actually paid.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Jahresabrechnung {
    /// Plant this statement covers.
    pub tr_id: String,
    /// Calendar year.
    pub billing_year: i16,
    /// Total energy fed in across the year.
    pub einspeisemenge_kwh: Decimal,
    /// Total Vergütung across the year.
    pub settlement_eur: Decimal,
    /// §52 EEG 2023 Pflichtzahlungen — a separate claim, never netted into
    /// `settlement_eur`.
    pub pflichtzahlung_eur: Decimal,
    /// How many of the twelve months carry a settlement.
    pub months_settled: i16,
    /// Which of the months the plant was **entitled to** carry no receipt.
    ///
    /// Bounded by the commissioning date and the Förderende: a plant commissioned
    /// in June is not missing January, and demanding twelve made its first year
    /// permanently `vorlaeufig`.
    pub missing_months: Vec<i16>,
    /// §51a quarter-hours accrued toward the Vergütungszeitraum.
    pub verlaengerungsanspruch_qh: i64,
    /// Corrections issued in the year (§ 147 AO / GoBD signal).
    pub correction_count: i16,
    /// `vorlaeufig` until every month is settled.
    pub status: String,
}

/// Build and store the annual reconciliation for one plant and year.
///
/// Each month contributes its **latest** receipt — the correction where one
/// exists, the original otherwise — so the statement equals what was actually
/// paid. Re-running replaces it, so it can be produced provisionally during the
/// year and finalised once the last entitled month is settled.
///
/// # Errors
///
/// Returns an error when the plant is unknown or the database is unreachable.
pub async fn run_jahresabrechnung(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    year: i16,
) -> anyhow::Result<Jahresabrechnung> {
    // The plant's entitlement period bounds which months the year can have.
    let Some(anlage) = fetch_anlage(pool, tenant, tr_id).await? else {
        anyhow::bail!("plant {tr_id} not found");
    };

    // One row per month: the **latest** receipt for it — the correction where one
    // exists, the original otherwise. A correction is a separate row that neither
    // adds to its month nor replaces the original in place, so exactly one of the
    // two is taken and never both.
    //
    // The months and the correction count come from **one** statement, so the
    // count always describes the rows it was summed with.
    let rows: Vec<(i16, Decimal, Decimal, Decimal, i64, i64)> = sqlx::query_as(
        r"WITH periode AS (
              SELECT * FROM settlement_receipts
               WHERE tr_id = $1 AND tenant = $2 AND billing_year = $3
          ), korrekturen AS (
              SELECT count(*) AS n FROM periode WHERE is_correction
          )
          SELECT DISTINCT ON (billing_month)
                 billing_month,
                 COALESCE(einspeisemenge_kwh, 0),
                 COALESCE(settlement_eur, 0),
                 COALESCE(pflichtzahlung_eur, 0),
                 COALESCE(verlaengerungsanspruch_qh, 0),
                 (SELECT n FROM korrekturen)
            FROM periode
           ORDER BY billing_month, is_correction DESC, settled_at DESC",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(year)
    .fetch_all(pool)
    .await
    .context("read settlement receipts for the year")?;

    // No receipts at all means no corrections either — the count rides on the
    // rows, so an empty year yields zero rather than a second query.
    let correction_count: i16 = rows.first().map_or(0, |(_, _, _, _, _, n)| {
        i16::try_from(*n).unwrap_or(i16::MAX)
    });

    let mut settled_months = std::collections::BTreeSet::new();
    let mut einspeisemenge_kwh = Decimal::ZERO;
    let mut settlement_eur = Decimal::ZERO;
    let mut pflichtzahlung_eur = Decimal::ZERO;
    let mut verlaengerungsanspruch_qh: i64 = 0;

    for (month, kwh, eur, pflicht, qh, _) in rows {
        settled_months.insert(month);
        einspeisemenge_kwh += kwh;
        settlement_eur += eur;
        // The § 52 Pflichtzahlung is stored **cumulatively** — each monthly row
        // carries the running claim to date, not that month's increment — so the
        // year's figure is the last (largest) reading and never the sum. Adding
        // them charges a year-long breach once per month: a 500 kW plant reports
        // ~390 000 EUR where 60 000 EUR is owed, and the figure is persisted into
        // `jahresabrechnungen`. `max` rather than "last row" because the rows are
        // not ordered here and a corrected month must never lower the claim.
        pflichtzahlung_eur = pflichtzahlung_eur.max(pflicht);
        verlaengerungsanspruch_qh += qh;
    }

    // Only the months the plant was actually entitled to can be missing. A plant
    // commissioned in June has no January receipt and never will, so demanding
    // twelve made its first year permanently `vorlaeufig` with five months
    // reported missing that were never owed — and the same at the Förderende.
    let erster = if anlage.inbetriebnahme.year() == i32::from(year) {
        anlage.inbetriebnahme.month() as i16
    } else if anlage.inbetriebnahme.year() > i32::from(year) {
        13 // commissioned after this year: no month is owed
    } else {
        1
    };
    // A plant with no calendar Förderende — a KWK plant, § 8 KWKG — is owed
    // every month of the year that follows its Inbetriebnahme.
    let letzter = match anlage.foerderendedatum {
        Some(ende) if ende.year() == i32::from(year) => ende.month() as i16,
        Some(ende) if ende.year() < i32::from(year) => 0,
        _ => 12,
    };
    let missing_months: Vec<i16> = (erster..=letzter)
        .filter(|m| !settled_months.contains(m))
        .collect();
    let months_settled = i16::try_from(settled_months.len()).unwrap_or(i16::MAX);
    let status = if missing_months.is_empty() {
        "endgueltig"
    } else {
        "vorlaeufig"
    };

    sqlx::query(
        r"INSERT INTO jahresabrechnungen
              (tr_id, tenant, billing_year, einspeisemenge_kwh, settlement_eur,
               pflichtzahlung_eur, months_settled, missing_months,
               verlaengerungsanspruch_qh, correction_count, status, updated_at)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now())
          ON CONFLICT (tr_id, tenant, billing_year) DO UPDATE
          SET einspeisemenge_kwh        = EXCLUDED.einspeisemenge_kwh,
              settlement_eur            = EXCLUDED.settlement_eur,
              pflichtzahlung_eur        = EXCLUDED.pflichtzahlung_eur,
              months_settled            = EXCLUDED.months_settled,
              missing_months            = EXCLUDED.missing_months,
              verlaengerungsanspruch_qh = EXCLUDED.verlaengerungsanspruch_qh,
              correction_count          = EXCLUDED.correction_count,
              status                    = EXCLUDED.status,
              updated_at                = now()",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(year)
    .bind(einspeisemenge_kwh)
    .bind(settlement_eur)
    .bind(pflichtzahlung_eur)
    .bind(months_settled)
    .bind(&missing_months)
    .bind(verlaengerungsanspruch_qh)
    .bind(correction_count)
    .bind(status)
    .execute(pool)
    .await
    .context("store Jahresabrechnung")?;

    Ok(Jahresabrechnung {
        tr_id: tr_id.to_owned(),
        billing_year: year,
        einspeisemenge_kwh,
        settlement_eur,
        pflichtzahlung_eur,
        months_settled,
        missing_months,
        verlaengerungsanspruch_qh,
        correction_count,
        status: status.to_owned(),
    })
}

// ── §§53b–54 EEG 2023 — recording and inspecting the facts that cut the AW ───

/// Record a Regionalnachweis period (§53b EEG 2023 i.V.m. §79a).
///
/// No amount is taken: §53b fixes 0,1 ct/kWh, so there is nothing here a
/// data-entry error could use to invent a different deduction.
pub async fn record_regionalnachweis(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    nachweis_ref: &str,
    effective_from: time::Date,
    effective_until: Option<time::Date>,
) -> anyhow::Result<uuid::Uuid> {
    let letzter = eeg_billing::aw_reductions::SECT53B_LETZTER_TAG;
    if effective_until.unwrap_or(effective_from) > letzter {
        return Err(crate::settle::Verweigert(format!(
            "Anlage {tr_id}: Regionalnachweis bis {} — für Strom, der nach dem {letzter} erzeugt \
             wird, wird keiner ausgestellt (§ 101 Abs. 1 Satz 1 EEG 2027)",
            effective_until.unwrap_or(effective_from)
        ))
        .into());
    }
    sqlx::query_scalar(
        r"INSERT INTO eeg_regionalnachweise
              (tr_id, tenant, nachweis_ref, effective_from, effective_until)
          VALUES ($1, $2, $3, $4, $5)
          RETURNING id",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(nachweis_ref)
    .bind(effective_from)
    .bind(effective_until)
    .fetch_one(pool)
    .await
    .context("record §53b Regionalnachweis")
}

/// What [`record_stromsteuerbefreiung`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stromsteuerbefreiungserfassung {
    /// The row now in force from `effective_from`.
    pub id: uuid::Uuid,
    /// `false` when the identical row already existed — a retried POST.
    pub neu: bool,
    /// The earlier row this one closed, ending the day before it starts.
    pub geschlossen: Option<uuid::Uuid>,
}

/// Record a granted Stromsteuerbefreiung (§53c EEG 2023).
///
/// The amount is stored because the statute ties the cut to "die Höhe der pro
/// Kilowattstunde gewährten Stromsteuerbefreiung". The schema caps it at the
/// §3 StromStG full rate and keeps one row in force per plant and day.
///
/// In one transaction:
/// - the identical row already on file is returned, not doubled — a retried
///   POST;
/// - a row starting later than the one in force closes it the day before;
/// - a different row on the same `effective_from`, or one overlapping a row
///   that starts after it, is refused: either would rewrite a figure already
///   on file rather than follow it.
///
/// # Errors
///
/// The refusals above; database failures.
pub async fn record_stromsteuerbefreiung(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    befreiung_ct_kwh: Decimal,
    rechtsgrundlage: &str,
    effective_from: time::Date,
    effective_until: Option<time::Date>,
) -> anyhow::Result<Stromsteuerbefreiungserfassung> {
    if effective_until.is_some_and(|u| u < effective_from) {
        anyhow::bail!(
            "§53c: effective_until {effective_until:?} liegt vor effective_from {effective_from}"
        );
    }
    let mut tx = pool.begin().await.context("begin §53c")?;
    // Serialise writers of one plant: the overlap check and the close below
    // read the rows they then change.
    let anlage: Option<String> = sqlx::query_scalar(
        "SELECT tr_id FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2 FOR UPDATE",
    )
    .bind(tr_id)
    .bind(tenant)
    .fetch_optional(&mut *tx)
    .await
    .context("lock plant for §53c")?;
    if anlage.is_none() {
        anyhow::bail!("§53c: EEG-Anlage {tr_id} nicht gefunden");
    }
    let rows: Vec<(uuid::Uuid, Decimal, String, time::Date, Option<time::Date>)> = sqlx::query_as(
        "SELECT id, befreiung_ct_kwh, rechtsgrundlage, effective_from, effective_until
           FROM eeg_stromsteuerbefreiungen
          WHERE tr_id = $1 AND tenant = $2
            AND (effective_until IS NULL OR effective_until >= $3)
            AND ($4::date IS NULL OR effective_from <= $4)
          ORDER BY effective_from",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(effective_from)
    .bind(effective_until)
    .fetch_all(&mut *tx)
    .await
    .context("read overlapping §53c rows")?;

    let mut geschlossen = None;
    for (id, ct, grundlage, von, bis) in &rows {
        if *von == effective_from {
            if *ct == befreiung_ct_kwh && grundlage == rechtsgrundlage && *bis == effective_until {
                return Ok(Stromsteuerbefreiungserfassung {
                    id: *id,
                    neu: false,
                    geschlossen: None,
                });
            }
            anyhow::bail!(
                "§53c: für {tr_id} ist ab {von} bereits {ct} ct/kWh erfasst — eine Korrektur \
                 beginnt an einem späteren Tag und schließt diese Zeile"
            );
        }
        if *von > effective_from {
            anyhow::bail!(
                "§53c: der Zeitraum ab {effective_from} überschneidet die ab {von} erfasste \
                 Befreiung von {ct} ct/kWh"
            );
        }
        // `von < effective_from`: the row in force when this one starts. It is
        // closed only where the new row runs at least as far, so a correction
        // never leaves the tail of the old period without a figure.
        let reicht_weiter = match (effective_until, bis) {
            (None, _) => true,
            (Some(neu), Some(alt)) => neu >= *alt,
            (Some(_), None) => false,
        };
        if !reicht_weiter {
            anyhow::bail!(
                "§53c: die ab {von} erfasste Befreiung läuft über {effective_until:?} hinaus — \
                 eine Korrektur ab {effective_from} muss ihren ganzen Rest abdecken"
            );
        }
        let tag_davor = effective_from
            .previous_day()
            .context("§53c: effective_from hat keinen Vortag")?;
        sqlx::query("UPDATE eeg_stromsteuerbefreiungen SET effective_until = $2 WHERE id = $1")
            .bind(id)
            .bind(tag_davor)
            .execute(&mut *tx)
            .await
            .context("close superseded §53c row")?;
        geschlossen = Some(*id);
    }

    let id: uuid::Uuid = sqlx::query_scalar(
        r"INSERT INTO eeg_stromsteuerbefreiungen
              (tr_id, tenant, befreiung_ct_kwh, rechtsgrundlage, effective_from, effective_until)
          VALUES ($1, $2, $3, $4, $5, $6)
          RETURNING id",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(befreiung_ct_kwh)
    .bind(rechtsgrundlage)
    .bind(effective_from)
    .bind(effective_until)
    .fetch_one(&mut *tx)
    .await
    .context("record §53c Stromsteuerbefreiung")?;
    tx.commit().await.context("commit §53c")?;
    Ok(Stromsteuerbefreiungserfassung {
        id,
        neu: true,
        geschlossen,
    })
}

/// Record §54 solar first-segment defects for a period.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn record_sect54_defekt(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    defekte: eeg_billing::Sect54SolarReduction,
    bnetza_ref: Option<&str>,
    notes: Option<&str>,
    effective_from: time::Date,
    effective_until: Option<time::Date>,
) -> anyhow::Result<uuid::Uuid> {
    sqlx::query_scalar(
        r"INSERT INTO eeg_sect54_solar_defekte
              (tr_id, tenant, zahlungsberechtigung_nach_18_monaten, flurstueck_abweichung,
               agri_nutzungsnachweis_fehlt, landesverordnung_nicht_erfuellt,
               bnetza_ref, notes, effective_from, effective_until)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
          RETURNING id",
    )
    .bind(tr_id)
    .bind(tenant)
    .bind(defekte.zahlungsberechtigung_nach_18_monaten)
    .bind(defekte.flurstueck_abweichung)
    .bind(defekte.agri_nutzungsnachweis_fehlt)
    .bind(defekte.landesverordnung_nicht_erfuellt)
    .bind(bnetza_ref)
    .bind(notes)
    .bind(effective_from)
    .bind(effective_until)
    .fetch_one(pool)
    .await
    .context("record §54 solar defect")
}

/// §54 Abs. 3 Satz 2/3 — close a defect period because the Nachweis arrived.
///
/// The statute makes the 2,5 ct deduction lapse *for the future* once the proof
/// is supplied, and retroactively for the periods it covers. Closing the period
/// is therefore the correct record: deleting the row would erase that the plant
/// was ever short, which the §147 AO audit trail needs.
///
/// Returns `false` when no open row matches.
pub async fn close_sect54_defekt(
    pool: &PgPool,
    tenant: &str,
    id: uuid::Uuid,
    effective_until: time::Date,
) -> anyhow::Result<bool> {
    let rows = sqlx::query(
        r"UPDATE eeg_sect54_solar_defekte
             SET effective_until = $3
           WHERE id = $1 AND tenant = $2 AND effective_until IS NULL",
    )
    .bind(id)
    .bind(tenant)
    .bind(effective_until)
    .execute(pool)
    .await
    .context("close §54 defect period")?
    .rows_affected();
    Ok(rows > 0)
}

/// Everything cutting a plant's anzulegender Wert on a given date, with the
/// statutory amounts spelled out.
///
/// This is the explainability path for the §§53b–54 band: a settlement changes
/// silently when one of these rows exists, so an operator needs to be able to
/// ask what is in force without reading the settlement back.
pub async fn aw_reduktionen_am(
    pool: &PgPool,
    tenant: &str,
    tr_id: &str,
    on: time::Date,
) -> anyhow::Result<serde_json::Value> {
    let mut conn = pool.acquire().await.context("acquire for AW reductions")?;
    let ctx = load_aw_reductions(&mut conn, tr_id, tenant, on, (on, on)).await?;

    let mut cuts = Vec::new();
    if ctx.regionalnachweis_ausgestellt {
        cuts.push(serde_json::json!({
            "paragraph": "§53b EEG 2023",
            "grund": "Regionalnachweis (§79a EEG) ausgestellt",
            "abzug_ct_kwh": eeg_billing::aw_reductions::SECT53B_REGIONALNACHWEIS_CT_KWH,
            "hinweis": "gilt nur bei gesetzlich bestimmtem anzulegendem Wert",
        }));
    }
    if let Some(ct) = ctx.stromsteuerbefreiung_ct_kwh {
        cuts.push(serde_json::json!({
            "paragraph": "§53c EEG 2023",
            "grund": "Stromsteuerbefreiung für durchgeleiteten Strom",
            "abzug_ct_kwh": eeg_billing::aw_reductions::stromsteuer_for_year(on.year()).map_or(ct, |s| ct.min(s)),
        }));
    }
    if let Some(s54) = ctx.sect54_solar {
        for (flag, absatz, grund, ct) in [
            (
                s54.zahlungsberechtigung_nach_18_monaten,
                "§54 Abs. 1 EEG 2023",
                "Zahlungsberechtigung erst nach dem 18. Kalendermonat beantragt",
                Some(eeg_billing::aw_reductions::SECT54_ABS1_ABS2_CT_KWH),
            ),
            (
                s54.flurstueck_abweichung,
                "§54 Abs. 2 EEG 2023",
                "Standort weicht von den Gebots-Flurstücken ab",
                Some(eeg_billing::aw_reductions::SECT54_ABS1_ABS2_CT_KWH),
            ),
            (
                s54.agri_nutzungsnachweis_fehlt,
                "§54 Abs. 3 EEG 2023",
                "Nachweis der gleichzeitigen landwirtschaftlichen Nutzung fehlt",
                Some(eeg_billing::aw_reductions::SECT54_ABS3_CT_KWH),
            ),
            (
                s54.landesverordnung_nicht_erfuellt,
                "§54 Abs. 4 EEG 2023",
                "Landesverordnung nach §37c Abs. 2 nicht erfüllt — AW auf null",
                None,
            ),
        ] {
            if flag {
                cuts.push(serde_json::json!({
                    "paragraph": absatz,
                    "grund": grund,
                    "abzug_ct_kwh": ct,
                    "setzt_aw_auf_null": ct.is_none(),
                }));
            }
        }
    }

    Ok(serde_json::json!({
        "tr_id": tr_id,
        "stichtag": on.to_string(),
        "reduktionen": cuts,
        "hinweis": "Alle §§53b–54-Abzüge mindern den anzulegenden Wert vor der \
                    Vergütungsformel; die gleitende Marktprämie ist bei null begrenzt.",
    }))
}

// ── §52 Abs. 1 EEG 2023 — the Pflichtverstoß register ────────────────────────

/// One recorded §52 Abs. 1 Pflichtverstoß.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PflichtverstossRecord {
    /// Row id — stable across a cure, so the history is followable.
    pub id: Uuid,
    /// Which Nummer of §52 Abs. 1.
    pub typ: eeg_billing::SanktionsTyp,
    /// First day the breach subsisted. §52 Abs. 2 counts calendar months from
    /// here.
    pub beginn: Date,
    /// Day the obligation was met. `None` while the breach is open; once set,
    /// §52 Abs. 3 Satz 1 Nr. 1 reduces the charge to 2 €/kW **back to
    /// `beginn`** for the Nummern that admit it.
    pub behoben_am: Option<Date>,
    /// §52 Abs. 3 Satz 2 — the breach was caused by a technical defect, so the
    /// defect month and the following one are waived (Nr. 1/3/4/8, breaches
    /// after 31.12.2023 only). The operator carries the Beweislast.
    pub technischer_defekt: bool,
    /// What was found, and by whom.
    pub notiz: Option<String>,
}

impl PflichtverstossRecord {
    /// Whether this record bears on the given billing month.
    ///
    /// §52 Abs. 2 charges „pro Kalendermonat, in dem ganz oder zeitweise ein
    /// Pflichtverstoß … vorliegt oder andauert", so a breach cured on the 5th
    /// still counts for that month — and one cured before the month began does
    /// not count for it at all.
    #[must_use]
    pub fn gilt_fuer(&self, billing_date: Date) -> bool {
        let monat = (billing_date.year(), billing_date.month());
        let nach_beginn = (self.beginn.year(), self.beginn.month()) <= monat;
        let vor_ende = self
            .behoben_am
            .is_none_or(|b| (b.year(), b.month()) >= monat);
        nach_beginn && vor_ende
    }
}

fn pflichtverstoss_from_row(row: &sqlx::postgres::PgRow) -> Option<PflichtverstossRecord> {
    use sqlx::Row as _;
    Some(PflichtverstossRecord {
        id: row.try_get("id").ok()?,
        typ: eeg_billing::SanktionsTyp::from_db_str(&row.try_get::<String, _>("typ").ok()?)?,
        beginn: row.try_get("beginn").ok()?,
        behoben_am: row.try_get("behoben_am").ok()?,
        technischer_defekt: row.try_get("technischer_defekt").ok()?,
        notiz: row.try_get("notiz").ok()?,
    })
}

/// Every recorded Pflichtverstoß of one plant, newest breach first.
///
/// # Errors
///
/// Database failures. A row whose `typ` no longer parses is skipped rather than
/// failing the read: it cannot be charged, and refusing the whole settlement
/// because of one unknown token would be worse.
pub async fn list_pflichtverstoesse(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    tr_id: &str,
) -> anyhow::Result<Vec<PflichtverstossRecord>> {
    let rows = sqlx::query(
        r"SELECT id, typ, beginn, behoben_am, technischer_defekt, notiz
          FROM eeg_pflichtverstoesse
          WHERE tenant = $1 AND tr_id = $2
          ORDER BY beginn DESC, erfasst_am DESC",
    )
    .bind(tenant)
    .bind(tr_id)
    .fetch_all(&mut *conn)
    .await
    .context("list Pflichtverstöße")?;
    Ok(rows.iter().filter_map(pflichtverstoss_from_row).collect())
}

/// Open a Pflichtverstoß against a plant.
///
/// # Errors
///
/// Database failures, including the partial unique index when one of that
/// Nummer is already open — the caller turns that into a `409`.
pub async fn open_pflichtverstoss(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    tr_id: &str,
    typ: eeg_billing::SanktionsTyp,
    beginn: Date,
    technischer_defekt: bool,
    notiz: Option<&str>,
) -> Result<PflichtverstossRecord, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(
        r"INSERT INTO eeg_pflichtverstoesse
              (id, tenant, tr_id, typ, beginn, technischer_defekt, notiz)
          VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(tenant)
    .bind(tr_id)
    .bind(typ.as_db_str())
    .bind(beginn)
    .bind(technischer_defekt)
    .bind(notiz)
    .execute(&mut *conn)
    .await?;
    Ok(PflichtverstossRecord {
        id,
        typ,
        beginn,
        behoben_am: None,
        technischer_defekt,
        notiz: notiz.map(ToOwned::to_owned),
    })
}

/// Close the open Pflichtverstoß of that Nummer.
///
/// `Ok(None)` when none is open — the caller answers `404` rather than opening
/// a closed one, because a cure without a breach is a data error.
///
/// # Errors
///
/// Database failures, including the `behoben_am >= beginn` constraint.
pub async fn close_pflichtverstoss(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    tr_id: &str,
    typ: eeg_billing::SanktionsTyp,
    behoben_am: Date,
) -> Result<Option<PflichtverstossRecord>, sqlx::Error> {
    let row = sqlx::query(
        r"UPDATE eeg_pflichtverstoesse
          SET behoben_am = $4, aktualisiert_am = now()
          WHERE tenant = $1 AND tr_id = $2 AND typ = $3 AND behoben_am IS NULL
          RETURNING id, typ, beginn, behoben_am, technischer_defekt, notiz",
    )
    .bind(tenant)
    .bind(tr_id)
    .bind(typ.as_db_str())
    .bind(behoben_am)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.as_ref().and_then(pflichtverstoss_from_row))
}

#[cfg(test)]
mod sect53c_tests {
    use super::sect53c_satz_fuer_periode as satz;
    use rust_decimal::dec;
    use time::macros::date;

    const VON: time::Date = date!(2026 - 04 - 01);
    const BIS: time::Date = date!(2026 - 04 - 30);

    #[test]
    fn a_figure_covering_the_month_is_its_rate() {
        assert_eq!(satz(&[], VON, BIS).unwrap(), None);
        let z = [(dec!(2.05), date!(2026 - 01 - 01), None)];
        assert_eq!(satz(&z, VON, BIS).unwrap(), Some(dec!(2.05)));
        // Two adjoining rows at one rate are one figure for the month.
        let z = [
            (
                dec!(2.05),
                date!(2026 - 01 - 01),
                Some(date!(2026 - 04 - 10)),
            ),
            (dec!(2.05), date!(2026 - 04 - 11), None),
        ];
        assert_eq!(satz(&z, VON, BIS).unwrap(), Some(dec!(2.05)));
    }

    #[test]
    fn a_figure_starting_ending_or_changing_inside_the_month_is_refused() {
        let beginnt = [(dec!(2.05), date!(2026 - 04 - 10), None)];
        assert!(
            format!("{:#}", satz(&beginnt, VON, BIS).unwrap_err())
                .contains("beginnt am 2026-04-10")
        );
        let endet = [(
            dec!(2.05),
            date!(2026 - 01 - 01),
            Some(date!(2026 - 04 - 20)),
        )];
        assert!(
            format!("{:#}", satz(&endet, VON, BIS).unwrap_err()).contains("endet am 2026-04-20")
        );
        let luecke = [
            (
                dec!(2.05),
                date!(2026 - 01 - 01),
                Some(date!(2026 - 04 - 05)),
            ),
            (dec!(2.05), date!(2026 - 04 - 10), None),
        ];
        assert!(
            format!("{:#}", satz(&luecke, VON, BIS).unwrap_err()).contains("endet am 2026-04-05")
        );
    }
}

#[cfg(test)]
mod ohne_zuordnung_tests {
    use super::*;
    use crate::config::Sect21cOhneZuordnung as P;
    use rust_decimal::dec;

    /// § 21c Abs. 1 Satz 3 EEG 2023 reaches only „Anlagen mit einer
    /// installierten Leistung von weniger als 200 Kilowatt"; the default pays
    /// nothing on a reading the operator has not chosen.
    #[test]
    fn a_plant_without_a_veraeusserungsform_follows_the_operators_reading() {
        assert!(ohne_zuordnung(P::AngabeVerlangen, dec!(10)).is_err());
        assert_eq!(
            ohne_zuordnung(P::Einspeiseverguetung, dec!(10)).unwrap(),
            VERGUETUNG
        );
        assert_eq!(
            ohne_zuordnung(P::UnentgeltlicheAbnahme, dec!(199.99)).unwrap(),
            UNENTGELTLICHE_ABNAHME
        );
        let e = ohne_zuordnung(P::UnentgeltlicheAbnahme, dec!(200)).unwrap_err();
        assert_eq!(e.policy, "unentgeltliche_abnahme");
    }

    #[test]
    fn the_default_reading_asks_for_the_veraeusserungsform() {
        let p: mako_service::policy::Policy<P> = mako_service::policy::Policy::default();
        assert_eq!(p.get(), P::AngabeVerlangen);
    }
}
