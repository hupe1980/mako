//! PostgreSQL data access for `vertragd`.
//!
//! | Module | Contents |
//! |---|---|
//! | [`kunden`] | Kunde, KundenIdentitaet, Person, Zahlungsinformation, GGV-Betreiber, BG-7 buyer projection |
//! | [`vertraege`] | Rahmenvertrag, Versorgungsvertrag, Vertragskomponente, Kündigung, Tarifwechsel |
//! | [`lifecycle`] | The queries the daily workers run: renewal, expiry, price-change notice, stuck dispatches |
//! | [`aggregator`] | § 41e EnWG Aggregatorverträge |
//! | [`sect14a`] | The § 14a EnWG module state of a supply component, valid-time |
//! | [`gdpr`] | DSGVO Art. 15 export and Art. 17 pseudonymisation |
//! | [`bestellungen`] | Online orders: Rechtsdokumente, Bestellnachweise, Bestellungen, Widerrufe |

pub mod aggregator;
pub mod bestellungen;
pub mod gdpr;
pub mod kunden;
pub mod lifecycle;
pub mod messstellenvertrag;
pub mod produkte;
pub mod sect14a;
pub mod vertraege;

use serde::{Deserialize, Serialize};
use time::Date;
use uuid::Uuid;

pub use aggregator::{
    AggregatorvertragRow, UpsertAggregatorvertragInput, find_active_aggregatorvertrag,
    list_aggregatorvertraege, upsert_aggregatorvertrag,
};
pub use gdpr::{GdprExportRow, anonymize_kunde, gdpr_export};
pub use kunden::{
    CreateKundeInput, KundeListRow, PortalWrite, RechnungsempfaengerRow, UpdateKundeInput,
    UpsertIdentitaetInput, deactivate_identitaet_by_sub, fetch_identitaet_by_sub, fetch_kunde,
    fetch_kunde_by_sub, fetch_occupancy, fetch_person, fetch_rechnungsempfaenger_by_ggv,
    fetch_rechnungsempfaenger_by_malo, fetch_rechnungsempfaenger_by_rahmenvertrag,
    fetch_zahlungsinformation, list_identitaeten, list_kunden, rechnungsempfaenger_of,
    update_kunde, update_letzter_login, upsert_ggv_betreiber, upsert_identitaet, upsert_kunde,
    upsert_person, upsert_zahlungsinformation,
};
pub use lifecycle::{
    Anmeldung, AnmeldungenSeite, AutoRenewalRow, ExpiringVertragRow, LOCK_ABLAUF,
    LOCK_AUTO_RENEWAL, LOCK_PREISANPASSUNG, MaloKunde, apply_auto_renewal, find_auto_renewal_due,
    find_auto_renewal_overdue, find_expiring_vertraege, kunden_zu_malos, list_anmeldungen,
    mark_ablauf_notified, mark_auto_renewal_notified, release_worker_lock, try_worker_lock,
};
pub use messstellenvertrag::{
    MessstellenvertragRow, MessstellenvertragView, UpsertMessstellenvertragInput,
    find_messstellenvertrag, record_kuendigung, upsert_messstellenvertrag,
};
pub use produkte::{
    AnzupassenderPreis, Initiator, MaloProduktSlice, ProduktSlice, malo_slices,
    malo_slices_for_component, offene_preisanpassungen, unangekuendigt_wirksame,
};
pub use sect14a::{
    Sect14aError, Sect14aInput, Sect14aModul, Sect14aSlice, malo_sect14a,
    malo_sect14a_for_component, record_sect14a, record_sect14a_for_issuer,
};
pub(crate) use vertraege::close_due_supply;
pub use vertraege::{
    AngebotTarifwechselInput, BillingCandidateRow, CreateKomponenteInput, CreateRahmenvertragInput,
    CreateVersorgungsvertragInput, InsertedKomponente, InsertedVertrag, KuendigungInput,
    KuendigungResult, KundeAnmeldedaten, PortfolioItemRow, RahmenvertragMaloRow, StornierungError,
    TarifwechselInput, WiderrufResult, beende_komponenten, billing_candidates_in_window,
    derive_vertrag_status, fetch_komponente, fetch_preisgarantie, fetch_rahmenvertrag,
    fetch_vertrag, fetch_vertrag_by_malo, insert_rahmenvertrag, insert_versorgungsvertrag,
    insert_versorgungsvertrag_tx, kuendige_vertrag, kuendigung_process_nachtragen,
    kunde_anmeldedaten, list_aktive_malo_ids, list_all_rahmenvertraege, list_billing_candidates,
    list_komponenten, list_offene_vertraege, list_pending_kuendigungen, list_portfolio_by_kunde,
    list_rahmenvertraege_by_kunde, list_rahmenvertrag_malos,
    list_versorgungsvertraege_by_rahmenvertrag, list_vertraege_by_kunde,
    list_vertraege_by_referenz, mark_kuendigung_bestaetigt, storniere_vertrag_tx,
    storno_anmeldung_nachtragen, storno_kuendigung_markieren, storno_marke_fortschreiben,
    supply_components, update_komponente_status, update_vertrag_status, upsert_preisgarantie,
    widerruf_kuendigung,
};

// ── Row types ─────────────────────────────────────────────────────────────────

/// A customer — the legal entity, never the portal user.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct KundeRow {
    pub id: Uuid,
    pub tenant: String,
    pub kunden_nr: Option<String>,
    pub kundentyp: String,
    /// § 3 Nr. 57 EnWG — decides three statutory deadlines, see [`crate::domain`].
    pub haushaltskunde: bool,
    pub geschaeftspartner: Option<serde_json::Value>,
    pub organisations_id: Option<String>,
    pub umsatzsteuer_id: Option<String>,
    pub zahlungsziel_tage: i32,
    /// § 13b Abs. 2 Nr. 5 lit. b UStG reverse-charge master data.
    pub stromwiederverkaeufer: bool,
    pub electricity_reseller_evidence:
        sqlx::types::Json<Vec<mako_markt::domain::ElectricityResellerEvidence>>,
    /// § 27 Abs. 38 Nr. 1/2 UStG Zustimmung to another electronic format;
    /// `None` = not recorded.
    pub zustimmung_sonstige_erechnung: Option<bool>,
    /// EDI agreement (§ 14 Abs. 1 Satz 6 Nr. 2 UStG); `None` = not recorded.
    pub edi_zustimmung: Option<bool>,
    /// Whether the agreed EDI extracts into EN 16931; `None` = not recorded.
    pub edi_extrahierbar: Option<bool>,
    pub sepa_erlaubt: bool,
    pub erp_customer_id: Option<String>,
    pub notizen: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

/// One portal user (OIDC identity) for a Kunde.
/// B2C: 1:1 with Kunde.  B2B: 1:N — multiple users share one company account.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct KundenIdentitaetRow {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub tenant: String,
    pub oidc_sub: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub standort_filter: Option<String>,
    pub aktiv: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub letzter_login: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

/// A B2B framework contract: shared terms for N Versorgungsverträge.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RahmenvertragRow {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub tenant: String,
    pub rahmenvertrag_nr: String,
    pub status: String,
    pub gueltig_von: Date,
    pub gueltig_bis: Option<Date>,
    pub kuendigungsfrist_monate: i32,
    pub auto_renewal: bool,
    pub renewal_monate: i32,
    pub preisanpassungsformel: Option<String>,
    pub portfolio_rabatt_prozent: Option<rust_decimal::Decimal>,
    pub angebot_id: Option<Uuid>,
    pub rechnungsstellung: String,
    pub sammelrechnung_intervall: Option<String>,
    pub erp_rahmenvertrag_id: Option<String>,
    pub notizen: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

/// A supply contract for one site.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct VersorgungsvertragRow {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub rahmenvertrag_id: Option<Uuid>,
    pub tenant: String,
    pub vertrags_nr: String,
    /// GRUNDVERSORGUNG | ERSATZVERSORGUNG | SONDERVERTRAG — see
    /// [`crate::domain::Vertragsart`]; every notice period branches on it.
    pub vertragsart: String,
    pub status: String,
    pub vertragsbeginn: Date,
    /// `None` = unbefristet (the only lawful shape after a consumer contract's
    /// tacit extension, § 309 Nr. 9 lit. b BGB).
    pub vertragsende: Option<Date>,
    pub kundentyp: String,
    /// § 13 BGB — whether the Kunde concludes this contract as a Verbraucher;
    /// `None` = not recorded.
    pub verbraucher: Option<bool>,
    pub preisgarantie_bis: Option<Date>,
    pub kuendigungsfrist_monate: i32,
    /// §40b EnWG billing cadence: MONATLICH / VIERTELJAEHRLICH /
    /// HALBJAEHRLICH / JAEHRLICH.
    pub abrechnungszyklus: String,
    pub auto_renewal: bool,
    pub renewal_monate: i32,
    pub kuendigung_grund: Option<String>,
    pub kuendigung_eingang: Option<Date>,
    pub kuendigung_zum: Option<Date>,
    /// § 41 Abs. 8 Nr. 2 EnWG: when the Textform confirmation went out.
    #[serde(with = "time::serde::rfc3339::option")]
    pub kuendigungsbestaetigung_am: Option<time::OffsetDateTime>,
    pub bundle_code: Option<String>,
    pub standort_bezeichnung: Option<String>,
    pub standort_adresse: Option<serde_json::Value>,
    pub zahlungsziel_tage: Option<i32>,
    pub erp_contract_id: Option<String>,
    pub notizen: Option<String>,
    /// `ONLINE` (concluded on `POST /api/v1/bestellungen`) or `SONSTIG`.
    pub abschlussweg: String,
    /// The Bestellnachweis of an online contract.
    pub bestellnachweis_id: Option<Uuid>,
    /// When the contract came about — the Widerrufsfrist's anchor
    /// (§ 356 Abs. 2 Nr. 2 BGB). Recorded for online contracts.
    #[serde(with = "time::serde::rfc3339::option")]
    pub vertragsschluss_am: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub completed_at: Option<time::OffsetDateTime>,
}

/// One marked market process of a component its contract ended — an entry of
/// `marktprozesse_offen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StornoVorgang<'a> {
    pub vorgang: crate::events::Marktvorgang,
    pub process_id: &'a str,
    pub stand: crate::events::StornoMarktprozess,
}

/// One supply position of a contract — a commodity at a market location.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct VertragskomponenteRow {
    pub id: Uuid,
    pub vertrag_id: Uuid,
    pub tenant: String,
    pub sparte: String,
    pub malo_id: Option<String>,
    pub melo_id: Option<String>,
    pub lf_mp_id: String,
    pub nb_mp_id: Option<String>,
    /// The Bilanzkreis the contract names; `None` leaves it to
    /// processd's single `standard` `[[lf.bilanzkreise]]` entry.
    pub bilanzkreis: Option<String>,
    pub lieferbeginn: Date,
    pub lieferende: Option<Date>,
    pub status: String,
    pub mako_process_id: Option<String>,
    /// `processd`'s process of the Kündigung beim Vorversorger, once it left.
    #[serde(skip)]
    pub kuendigung_process_id: Option<String>,
    /// The answer the Kündigung beim Vorversorger last received.
    #[serde(skip)]
    pub kuendigung_antwortcode: Option<String>,
    #[serde(skip)]
    pub kuendigung_codeliste: Option<String>,
    /// `OFFEN`, `BESTAETIGT` or `BEENDET` on a component the contract ended
    /// while its Anmeldung was with the market
    /// ([`crate::events::StornoMarktprozess`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storno_anmeldung: Option<String>,
    /// The same for its Kündigung beim Vorversorger; a component can carry
    /// both marks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storno_kuendigung: Option<String>,
    pub abgelehnt_erc: Option<String>,
    pub abgelehnt_reason: Option<String>,
    pub ablese_auftrag_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_item_id: Option<String>,
    pub sharing_community_id: Option<String>,
    pub fulfillment_data: Option<serde_json::Value>,
}

impl VertragskomponenteRow {
    /// Each market process this component is marked for, with `processd`'s
    /// id of it and where it stands: the Anmeldung first, then the Kündigung
    /// beim Vorversorger.
    #[must_use]
    pub fn storno_vorgaenge(&self) -> Vec<StornoVorgang<'_>> {
        use crate::events::{Marktvorgang, StornoMarktprozess};
        [
            (
                Marktvorgang::Anmeldung,
                &self.mako_process_id,
                &self.storno_anmeldung,
            ),
            (
                Marktvorgang::KuendigungVorversorger,
                &self.kuendigung_process_id,
                &self.storno_kuendigung,
            ),
        ]
        .into_iter()
        .filter_map(|(vorgang, process_id, marke)| {
            Some(StornoVorgang {
                vorgang,
                process_id: process_id.as_deref()?,
                stand: StornoMarktprozess::from_db(marke.as_deref()?)?,
            })
        })
        .collect()
    }

    /// Commodities whose supply start and end run through MaKo (GPKE /
    /// GeLi Gas). Everything else — HEMS, e-mobility, services — is fulfilled
    /// directly and never produces a UTILMD.
    #[must_use]
    pub fn requires_mako_workflow(sparte: &str) -> bool {
        matches!(
            sparte,
            "STROM"
                | "GAS"
                | "WAERME"
                | "SOLAR"
                | "EEG"
                | "EINSPEISUNG"
                | "WAERMEPUMPE"
                | "WALLBOX"
        )
    }

    /// `true` when this component's supply runs through MaKo.
    #[must_use]
    pub fn is_mako(&self) -> bool {
        Self::requires_mako_workflow(&self.sparte)
    }
}

// ── Shared idempotency helper ────────────────────────────────────────────────

/// The event identity commits with its effects. A re-signed delivery must keep the original body.
#[must_use = "a replay must skip the business write"]
pub async fn idempotent_event(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    source: &str,
    event_id: &str,
    body: &[u8],
) -> mako_service::ApiResult<bool> {
    use mako_service::ApiError;
    use sha2::{Digest as _, Sha256};

    let digest = Sha256::digest(body);
    let result = sqlx::query(
        "INSERT INTO received_events (tenant, source, event_id, body_digest) VALUES ($1, $2, $3, $4)
         ON CONFLICT (tenant, source, event_id) DO NOTHING",
    )
    .bind(tenant)
    .bind(source)
    .bind(event_id)
    .bind(digest.as_slice())
    .execute(&mut *conn)
    .await.map_err(ApiError::internal)?;
    if result.rows_affected() == 1 {
        return Ok(true);
    }
    // A concurrent winner is visible in the next READ COMMITTED statement.
    let same: bool = sqlx::query_scalar(
        "SELECT body_digest=$4 FROM received_events WHERE tenant=$1 AND source=$2 AND event_id=$3",
    )
    .bind(tenant)
    .bind(source)
    .bind(event_id)
    .bind(digest.as_slice())
    .fetch_one(conn)
    .await
    .map_err(ApiError::internal)?;
    if !same {
        return Err(ApiError::conflict("event identity has different bytes")
            .with_code("event_delivery_conflict"));
    }
    Ok(false)
}

/// A `Deserialize` helper for the many optional date fields on request bodies.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(transparent)]
pub struct IsoDate(pub Date);
