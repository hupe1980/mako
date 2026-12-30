//! Rahmenverträge, Versorgungsverträge and their supply components.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row as _};
use time::Date;
use uuid::Uuid;

use super::{RahmenvertragRow, VersorgungsvertragRow, VertragskomponenteRow};
use crate::events::{Marktvorgang, StornoMarktprozess};
use crate::kuendigung_vorversorger::{KuendigungStatus, Marktlage, storno_marken};
use crate::{domain, outbound};

// ── Input types ───────────────────────────────────────────────────────────────

/// Create a B2B framework contract.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRahmenvertragInput {
    pub gueltig_von: Date,
    pub gueltig_bis: Option<Date>,
    pub kuendigungsfrist_monate: Option<i32>,
    pub auto_renewal: Option<bool>,
    pub renewal_monate: Option<i32>,
    pub preisanpassungsformel: Option<String>,
    pub portfolio_rabatt_prozent: Option<rust_decimal::Decimal>,
    pub rechnungsstellung: Option<String>, // EINZEL | SAMMEL | POSITIONEN
    pub sammelrechnung_intervall: Option<String>,
    pub erp_rahmenvertrag_id: Option<String>,
    /// Traceability link to the B2B Angebot that led here (CPQ pipeline).
    pub angebot_id: Option<Uuid>,
    pub notizen: Option<String>,
}

/// Create a supply contract with its commodity components.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateVersorgungsvertragInput {
    pub rahmenvertrag_id: Option<Uuid>, // B2B: usually set; B2C: None
    pub kundentyp: String,
    /// § 13 BGB — whether the Kunde concludes this contract as a Verbraucher.
    /// accountingd charges the § 288 Abs. 2 BGB Verzugszins and the Abs. 5
    /// Pauschale only on `false`; omitted records nothing, and neither is
    /// charged.
    #[serde(default)]
    pub verbraucher: Option<bool>,
    /// GRUNDVERSORGUNG | ERSATZVERSORGUNG | SONDERVERTRAG. Defaults to
    /// SONDERVERTRAG — the regime with the least statutory privilege, so an
    /// omission cannot silently claim Grundversorgungs-Fristen.
    pub vertragsart: Option<String>,
    pub bundle_code: Option<String>,
    pub vertragsbeginn: Date,
    pub vertragsende: Option<Date>,
    pub kuendigungsfrist_monate: Option<i32>,
    pub preisgarantie_bis: Option<Date>,
    pub abrechnungszyklus: Option<String>,
    pub auto_renewal: Option<bool>,
    /// `0` (the default) extends into an unbefristeten Vertrag — the only
    /// lawful tacit extension of a consumer contract (§ 309 Nr. 9 lit. b BGB).
    pub renewal_monate: Option<i32>,
    pub standort_bezeichnung: Option<String>,
    /// BO4E `Adresse` of the supply location.
    ///
    /// Crosses [the BO4E gate](mako_markt::bo4e::decode) during
    /// deserialization; the stored JSONB is the canonical round-trip.
    pub standort_adresse: Option<mako_markt::bo4e::Bo4e<rubo4e::current::Adresse>>,
    pub zahlungsziel_tage: Option<i32>,
    pub erp_contract_id: Option<String>,
    pub notizen: Option<String>,
    pub komponenten: Vec<CreateKomponenteInput>,
    /// The Netzbetreiber's 55013 an Ersatzversorgung was opened from; `None`
    /// for a contract created through the API. Never read from a request.
    #[serde(skip)]
    pub eog_quelle: Option<&'static str>,
}

impl CreateVersorgungsvertragInput {
    /// An Ersatzversorgung is the Netzbetreiber's Zuordnung (§ 38 Abs. 1 EnWG,
    /// GPKE Teil 2 Kap. 2.3.2), so its components are never registered by the
    /// supplier.
    #[must_use]
    pub fn meldet_an(&self, k: &CreateKomponenteInput) -> bool {
        k.wird_angemeldet() && self.vertragsart.as_deref() != Some("ERSATZVERSORGUNG")
    }
}

/// One commodity position of a supply contract.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateKomponenteInput {
    pub sparte: String,
    pub malo_id: Option<String>,
    /// Messlokation.
    pub melo_id: Option<String>,
    pub nb_mp_id: Option<String>,
    /// The Bilanzkreis this supply runs in. Absent, processd
    /// uses its single `standard` `[[lf.bilanzkreise]]` entry and refuses the
    /// Anmeldung when there is none.
    #[serde(default)]
    pub bilanzkreis: Option<String>,
    pub product_code: String,
    pub lieferbeginn: Date,
    pub lieferende: Option<Date>,
    /// The annual consumption in kWh the tariff was agreed against.
    ///
    /// What selects a Preisstaffel. A flat-priced product does not need it; a
    /// tiered one cannot be billed without it, and `billingd` refuses the
    /// product rather than picking a tier.
    #[serde(default)]
    pub jahresverbrauch_kwh: Option<rust_decimal::Decimal>,
    /// Why the supply begins — the Anmeldung's `SG4 STS+7` Transaktionsgrund.
    /// Required for every component registered at the NB: a GAS one states
    /// any of the four, every other one `WECHSEL` or `UMZUG`, the two the
    /// Strom Anmeldung 55001 admits.
    #[serde(default)]
    pub lieferbeginn_anlass: Option<domain::Lieferbeginnanlass>,
    /// Who holds the Netznutzungsvertrag with the NB (`CAV+Z74`). Required for
    /// a GAS component registered at the NB.
    #[serde(default)]
    pub netznutzungsvertrag: Option<mako_markt::utilmd_stammdaten::Netznutzungsvertrag>,
    /// Who pays the Netznutzung (`CAV+Z73`). Required for a GAS component
    /// registered at the NB.
    #[serde(default)]
    pub netznutzung_zahler: Option<mako_markt::utilmd_stammdaten::NetznutzungZahler>,
    /// Gemeinderabatt in Prozent (`QTY+Z16`, 0 to 10) — `0` for a Kunde that
    /// is not the Gemeinde. Required for a GAS component registered at the NB.
    #[serde(default)]
    pub gemeinderabatt_prozent: Option<rust_decimal::Decimal>,
    /// Grundlage zur Verringerung der Umlagen nach EnFG (`CCI+Z61`: `ZF9`,
    /// `ZG0`, `ZG1`). Required for every component `start-supply` registers.
    #[serde(default)]
    pub enfg_grundlage: Option<String>,
    /// Grund der Privilegierung nach EnFG (`CAV`, `ZU5` … `ZV3`) — beside
    /// `ZF9` and nowhere else.
    #[serde(default)]
    pub enfg_grund: Option<String>,
    /// Plant MeLo named by the sharing agreement.
    pub sharing_community_id: Option<rubo4e::identifiers::MeloId>,
    pub fulfillment_data: Option<serde_json::Value>,
    /// The § 14a EnWG modules the customer chose with this Strom component,
    /// recorded from its Lieferbeginn.
    #[serde(default)]
    pub sect14a: Option<super::sect14a::Sect14aIntake>,
    /// The customer's previous supplier.
    #[serde(default)]
    pub vorversorger: Option<crate::kuendigung_vorversorger::Vorversorger>,
    /// Terminate the old contract on the customer's behalf before the
    /// Anmeldung (55016 / 44016).
    #[serde(default)]
    pub kuendigung_beim_vorversorger:
        Option<crate::kuendigung_vorversorger::KuendigungBeimVorversorger>,
}

impl CreateKomponenteInput {
    /// The sales-edge facts held to their rules before anything is written:
    /// the § 14a module set, the previous supplier and the Kündigung request.
    ///
    /// # Errors
    ///
    /// The first refusal, with its stable `code`.
    pub fn pruefe_vertriebsangaben(
        &self,
        vertragsart: &str,
        heute: Date,
    ) -> std::result::Result<(), crate::kuendigung_vorversorger::Ablehnung> {
        if let Some(s) = &self.sect14a {
            s.pruefe(&self.sparte)
                .map_err(|e| crate::kuendigung_vorversorger::Ablehnung {
                    code: e.code(),
                    message: match e {
                        super::sect14a::Sect14aIntakeFehler::Leer => {
                            "sect14a.module states no module".to_owned()
                        }
                        super::sect14a::Sect14aIntakeFehler::NurStrom => format!(
                            "a § 14a module needs a STROM component, not {}",
                            self.sparte
                        ),
                        super::sect14a::Sect14aIntakeFehler::Kombination => {
                            "BK8-22/010-A offers Modul 1 or Modul 2, and Modul 3 only beside \
                             Modul 1 (Tenor 2 a, 3 a)"
                                .to_owned()
                        }
                    },
                })?;
        }
        crate::kuendigung_vorversorger::pruefe(
            self.vorversorger.as_ref(),
            self.kuendigung_beim_vorversorger.as_ref(),
            vertragsart,
            &self.sparte,
            heute,
        )
    }

    /// `true` when the component is registered at the NB on creation — the
    /// condition [`insert_versorgungsvertrag`] enqueues the Lieferbeginn on.
    #[must_use]
    pub fn wird_angemeldet(&self) -> bool {
        VertragskomponenteRow::requires_mako_workflow(&self.sparte)
            && self.malo_id.is_some()
            && self.nb_mp_id.is_some()
    }

    /// The Strom Anmeldung 55001 of this component, from it and the
    /// contract's Kunde. `Ok(None)` for a GAS component and for one not
    /// registered at the NB.
    ///
    /// # Errors
    ///
    /// Each fact the 55001 needs and the contract does not state.
    pub fn strom_anmeldung(
        &self,
        kunde: &KundeAnmeldedaten,
    ) -> std::result::Result<Option<outbound::StromAnmeldung>, Vec<String>> {
        if self.sparte == "GAS" || !self.wird_angemeldet() {
            return Ok(None);
        }
        outbound::StromAnmeldung::aus_vertrag(
            self.lieferbeginn_anlass,
            kunde.haushaltskunde,
            self.enfg_grundlage.as_deref(),
            self.enfg_grund.as_deref(),
            kunde.kunde.clone(),
        )
        .map(Some)
    }

    /// The GeLi Gas Anmeldung of this component, from it, its contract and the
    /// contract's Kunde. `Ok(None)` for every component that is not a GAS one
    /// registered at the NB.
    ///
    /// # Errors
    ///
    /// Each fact the 44001 needs and the contract does not state.
    pub fn gas_anmeldung(
        &self,
        abrechnungszyklus: &str,
        kunde: &KundeAnmeldedaten,
    ) -> std::result::Result<Option<outbound::GasAnmeldung>, Vec<String>> {
        if self.sparte != "GAS" || !self.wird_angemeldet() {
            return Ok(None);
        }
        outbound::GasAnmeldung::aus_vertrag(
            self.lieferbeginn_anlass,
            abrechnungszyklus,
            kunde.haushaltskunde,
            self.netznutzungsvertrag,
            self.netznutzung_zahler,
            self.gemeinderabatt_prozent,
            kunde.kunde.clone(),
        )
        .map(Some)
    }
}

/// The Kunde `customer_id` as a GeLi Gas Anmeldung names him; `standort` is the
/// contract's supply address, his Korrespondenzanschrift where he has none of
/// his own (see [`domain::utilmd_kunde`]). `None` when there is no such Kunde.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn kunde_anmeldedaten(
    conn: &mut sqlx::PgConnection,
    customer_id: Uuid,
    tenant: &str,
    standort: Option<&mako_markt::bo4e::Bo4e<rubo4e::current::Adresse>>,
) -> Result<Option<KundeAnmeldedaten>> {
    let row: Option<(bool, Option<serde_json::Value>, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT haushaltskunde, geschaeftspartner, person FROM kunden
             WHERE id=$1 AND tenant=$2",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|(haushaltskunde, gp, person)| KundeAnmeldedaten {
        haushaltskunde,
        kunde: domain::utilmd_kunde(gp.as_ref(), person.as_ref(), standort.map(|a| &**a)),
    }))
}

/// The contract's Kunde as a GeLi Gas Anmeldung names him.
#[derive(Debug, Clone)]
pub struct KundeAnmeldedaten {
    /// The Kunde's `haushaltskunde` — `SG10 CCI+++Z15`/`Z18`.
    pub haushaltskunde: bool,
    /// Name and Korrespondenzanschrift — `SG12 NAD+Z09`/`Z04`/`Z05`.
    pub kunde: mako_markt::utilmd_stammdaten::Kunde,
}

/// Terminate a contract.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KuendigungInput {
    /// The day supply ends.
    pub lieferende: Date,
    /// Why — it decides the notice period. See [`domain::Kuendigungsgrund`].
    #[serde(default = "default_grund")]
    pub grund: domain::Kuendigungsgrund,
    /// For a § 41 Abs. 5 Satz 4 Sonderkündigung: the day the announced price
    /// change takes effect. The termination ends the contract exactly then.
    #[serde(default)]
    pub preisanpassung_wirksam_zum: Option<Date>,
    /// When the customer's notice arrived. Defaults to today; an operator
    /// entering a letter that arrived last week must be able to say so,
    /// because the notice period runs from receipt, not from data entry.
    #[serde(default)]
    pub eingang: Option<Date>,
    pub bemerkung: Option<String>,
}

impl KuendigungInput {
    /// Ordinary supplier termination requires a contractual right and must respect a fixed term.
    pub(crate) fn supplier_terms_allow(&self, contract: &VersorgungsvertragRow) -> bool {
        self.grund != domain::Kuendigungsgrund::SupplierOrdinary
            || (contract.vertragsart == "SONDERVERTRAG"
                && contract
                    .vertragsende
                    .is_none_or(|end| self.lieferende >= end))
    }
}

const fn default_grund() -> domain::Kuendigungsgrund {
    domain::Kuendigungsgrund::Ordentlich
}

/// Change the product of one component.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TarifwechselInput {
    /// UUID of the Vertragskomponente to be re-tariffed.
    pub komp_id: Uuid,
    /// New product code in `productd`.
    pub new_product_code: String,
    /// When the new tariff takes effect.
    pub wirksamkeit: Date,
    /// The party initiating the change.
    pub initiator: crate::pg::produkte::Initiator,
    pub grund: Option<String>,
    /// Operator override: bypass the `preisgarantie_bis` contract lock.
    /// Only for operators with a documented price-lock waiver; every use is
    /// logged to `preisgarantie_override_log`.
    #[serde(default)]
    pub override_preisgarantie: bool,
    /// Price changes as announced (§ 41 Abs. 5 Satz 3 EnWG). Required for a rendered notice.
    #[serde(default)]
    pub preise: Vec<crate::dokumente::PreisPosition>,
}

/// Move one component to the product of an offer the customer accepted.
///
/// Names no product and no price: both come from the offer as `productd` froze
/// it, so a caller cannot choose a product nobody offered this customer.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AngebotTarifwechselInput {
    /// The Vertragskomponente the switch applies to.
    pub komp_id: Uuid,
    /// The frozen Endkunden-Angebot in `productd`.
    pub angebot_id: Uuid,
    /// When the new tariff takes effect — after today.
    pub wirksamkeit: Date,
    pub grund: Option<String>,
}

// ── Insert results ────────────────────────────────────────────────────────────

/// A component row as it exists after insert — carries the real primary key the
/// MaKo dispatch needs, not a request-body echo.
#[derive(Debug, Clone)]
pub struct InsertedKomponente {
    pub id: Uuid,
    pub sparte: String,
    pub malo_id: Option<String>,
    pub melo_id: Option<String>,
    pub nb_mp_id: Option<String>,
    pub lieferbeginn: Date,
}

#[derive(Debug)]
pub struct ContractOwnerConflict;

impl std::fmt::Display for ContractOwnerConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the supplied customer cannot own this contract reference")
    }
}

impl std::error::Error for ContractOwnerConflict {}

/// Result of [`insert_versorgungsvertrag`].
#[derive(Debug, Clone)]
pub struct InsertedVertrag {
    pub id: Uuid,
    pub vertrags_nr: String,
    pub is_new: bool,
    pub komponenten: Vec<InsertedKomponente>,
    /// How many Lieferbeginn tasks the insert enqueued. Zero on an idempotent
    /// replay, which is what stops a re-POST firing a second UTILMD.
    pub dispatched: usize,
}

// ── Rahmenvertrag ─────────────────────────────────────────────────────────────

/// Reuse an ERP framework reference only for the same customer.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn insert_rahmenvertrag(
    pool: impl sqlx::PgExecutor<'_>,
    customer_id: Uuid,
    tenant: &str,
    input: &CreateRahmenvertragInput,
) -> Result<Uuid> {
    let id = Uuid::new_v4();
    // Lock against erasure. The tenant FK rejects a missing owner.
    let row = sqlx::query(
        "INSERT INTO rahmenvertraege
         (id,customer_id,tenant,gueltig_von,gueltig_bis,
          kuendigungsfrist_monate,auto_renewal,renewal_monate,
          preisanpassungsformel,portfolio_rabatt_prozent,
          rechnungsstellung,sammelrechnung_intervall,erp_rahmenvertrag_id,angebot_id,notizen)
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15
          WHERE (SELECT erased_at FROM kunden WHERE id=$2 AND tenant=$3 FOR UPDATE) IS NULL
         ON CONFLICT (tenant,erp_rahmenvertrag_id) WHERE erp_rahmenvertrag_id IS NOT NULL
           DO UPDATE SET updated_at=now()
           WHERE rahmenvertraege.customer_id = EXCLUDED.customer_id
         RETURNING id",
    )
    .bind(id)
    .bind(customer_id)
    .bind(tenant)
    .bind(input.gueltig_von)
    .bind(input.gueltig_bis)
    .bind(input.kuendigungsfrist_monate.unwrap_or(3))
    .bind(input.auto_renewal.unwrap_or(true))
    .bind(input.renewal_monate.unwrap_or(12))
    .bind(&input.preisanpassungsformel)
    .bind(input.portfolio_rabatt_prozent.as_ref())
    .bind(input.rechnungsstellung.as_deref().unwrap_or("EINZEL"))
    .bind(&input.sammelrechnung_intervall)
    .bind(&input.erp_rahmenvertrag_id)
    .bind(input.angebot_id)
    .bind(&input.notizen)
    .fetch_optional(pool)
    .await?
    .ok_or(ContractOwnerConflict)?;
    Ok(row.try_get("id")?)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_rahmenvertrag(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
) -> Result<Option<RahmenvertragRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM rahmenvertraege WHERE id=$1 AND tenant=$2")
            .bind(id)
            .bind(tenant)
            .fetch_optional(pool)
            .await?,
    )
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_all_rahmenvertraege(
    pool: &PgPool,
    tenant: &str,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<RahmenvertragRow>> {
    Ok(sqlx::query_as(
        r"SELECT * FROM rahmenvertraege
          WHERE tenant = $1
            AND ($2::TEXT IS NULL OR status = $2)
          ORDER BY gueltig_von DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(status)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_rahmenvertraege_by_kunde(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Vec<RahmenvertragRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM rahmenvertraege WHERE customer_id=$1 AND tenant=$2 ORDER BY gueltig_von DESC",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

/// One active supply site of a Rahmenvertrag — what a Sammelrechnung enumerates.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RahmenvertragMaloRow {
    pub malo_id: String,
    pub sparte: String,
    /// The product this site is on **today**, or `None` when its supply has
    /// not started yet.
    ///
    /// A site whose Lieferbeginn is still ahead must still appear — a bundle
    /// that silently omits it under-bills — so this is an outer lookup, and
    /// billingd resolves the per-period product through
    /// `GET /api/v1/malo/{malo_id}/produkte` anyway.
    pub product_code: Option<String>,
    pub standort_bezeichnung: Option<String>,
    pub kundentyp: String,
}

/// List active MaLos of a Rahmenvertrag with the product each is on.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_rahmenvertrag_malos(
    pool: &PgPool,
    rahmenvertrag_id: Uuid,
    tenant: &str,
) -> Result<Vec<RahmenvertragMaloRow>> {
    Ok(sqlx::query_as::<_, RahmenvertragMaloRow>(
        r"SELECT k.malo_id, k.sparte, p.product_code,
                 vv.standort_bezeichnung, ku.kundentyp
          FROM vertragskomponenten k
          JOIN versorgungsvertraege vv ON vv.id = k.vertrag_id
          JOIN kunden ku               ON ku.id = vv.customer_id
          LEFT JOIN LATERAL (
              SELECT product_code FROM komponenten_produkte
               WHERE komp_id = k.id AND gueltig_von <= heute()
                 AND (gueltig_bis IS NULL OR gueltig_bis > heute())
               LIMIT 1
          ) p ON TRUE
          WHERE vv.rahmenvertrag_id = $1
            AND vv.tenant           = $2
            AND k.status IN ('AKTIV', 'BESTAETIGT')
            AND k.malo_id IS NOT NULL
          ORDER BY k.malo_id",
    )
    .bind(rahmenvertrag_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_versorgungsvertraege_by_rahmenvertrag(
    pool: &PgPool,
    rahmenvertrag_id: Uuid,
    tenant: &str,
) -> Result<Vec<VersorgungsvertragRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM versorgungsvertraege
         WHERE rahmenvertrag_id = $1 AND tenant = $2
           AND status IN ('AKTIV', 'TEILERFUELLUNG', 'GEKÜNDIGT')
         ORDER BY vertragsbeginn",
    )
    .bind(rahmenvertrag_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

// ── Versorgungsvertrag ────────────────────────────────────────────────────────

/// Create a supply contract with its components and their Lieferbeginn tasks —
/// all in one transaction.
///
/// The contract, its components and the intent to register them at the NB
/// either all exist or none do. Inserting the components outside a transaction
/// left contracts with half their commodities on any failure, and dispatching
/// from a detached task lost the registration on any restart.
///
/// For the same owner, framework and proof, replay returns the existing contract with
/// `is_new = false`, no components and nothing enqueued.
///
/// # Errors
///
/// Propagates storage errors, and refuses a gas component whose Anmeldung
/// lacks a contract fact (see [`CreateKomponenteInput::gas_anmeldung`]).
pub async fn insert_versorgungsvertrag(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    lf_mp_id: &str,
    input: &CreateVersorgungsvertragInput,
) -> Result<InsertedVertrag> {
    let mut tx = pool.begin().await?;
    let inserted =
        insert_versorgungsvertrag_tx(&mut tx, customer_id, tenant, lf_mp_id, input, None).await?;
    tx.commit().await?;
    Ok(inserted)
}

/// [`insert_versorgungsvertrag`] inside the caller's transaction.
///
/// `online` is the only way a contract is written with `abschlussweg =
/// 'ONLINE'`: an [`OnlineVertragsschluss`](super::bestellungen::OnlineVertragsschluss)
/// cannot be built without a stored Bestellnachweis, so a consumer's online
/// contract without one is unrepresentable in Rust as well as refused by the
/// schema's `vv_online_verbraucher_nachweis` (§ 312j Abs. 4 BGB).
///
/// # Errors
///
/// Propagates storage errors.
pub async fn insert_versorgungsvertrag_tx(
    tx: &mut sqlx::PgConnection,
    customer_id: Uuid,
    tenant: &str,
    lf_mp_id: &str,
    input: &CreateVersorgungsvertragInput,
    online: Option<&super::bestellungen::OnlineVertragsschluss>,
) -> Result<InsertedVertrag> {
    let id = Uuid::new_v4();
    // Lock against erasure. The tenant FK rejects a missing owner.
    let row = sqlx::query(
        "INSERT INTO versorgungsvertraege
         (id,customer_id,rahmenvertrag_id,tenant,kundentyp,vertragsart,bundle_code,
          vertragsbeginn,vertragsende,kuendigungsfrist_monate,
          preisgarantie_bis,abrechnungszyklus,auto_renewal,renewal_monate,
          standort_bezeichnung,standort_adresse,zahlungsziel_tage,erp_contract_id,notizen,
          verbraucher,abschlussweg,bestellnachweis_id,vertragsschluss_am)
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
                 $21,$22,$23
          WHERE (SELECT erased_at FROM kunden WHERE id=$2 AND tenant=$4 FOR UPDATE) IS NULL
         ON CONFLICT (tenant,erp_contract_id) WHERE erp_contract_id IS NOT NULL
           DO UPDATE SET updated_at=now()
           WHERE versorgungsvertraege.customer_id = EXCLUDED.customer_id
             AND versorgungsvertraege.rahmenvertrag_id IS NOT DISTINCT FROM EXCLUDED.rahmenvertrag_id
             AND versorgungsvertraege.bestellnachweis_id IS NOT DISTINCT FROM EXCLUDED.bestellnachweis_id
         RETURNING id, vertrags_nr, created_at, id = $1 AS is_new_insert",
    )
    .bind(id)
    .bind(customer_id)
    .bind(input.rahmenvertrag_id)
    .bind(tenant)
    .bind(&input.kundentyp)
    .bind(input.vertragsart.as_deref().unwrap_or("SONDERVERTRAG"))
    .bind(&input.bundle_code)
    .bind(input.vertragsbeginn)
    .bind(input.vertragsende)
    .bind(input.kuendigungsfrist_monate.unwrap_or(1))
    .bind(input.preisgarantie_bis)
    .bind(input.abrechnungszyklus.as_deref().unwrap_or("JAEHRLICH"))
    .bind(input.auto_renewal.unwrap_or(false))
    .bind(input.renewal_monate.unwrap_or(0))
    .bind(&input.standort_bezeichnung)
    .bind(
        input
            .standort_adresse
            .as_ref()
            .map(mako_markt::bo4e::Bo4e::canonical_json)
            .transpose()?,
    )
    .bind(input.zahlungsziel_tage)
    .bind(&input.erp_contract_id)
    .bind(&input.notizen)
    .bind(input.verbraucher)
    .bind(if online.is_some() {
        "ONLINE"
    } else {
        "SONSTIG"
    })
    .bind(online.map(super::bestellungen::OnlineVertragsschluss::nachweis_id))
    .bind(online.map(super::bestellungen::OnlineVertragsschluss::am))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ContractOwnerConflict)?;

    let actual_id: Uuid = row.try_get("id")?;
    let vertrags_nr: String = row.try_get("vertrags_nr")?;
    // `id = $1` is true only for a genuine insert; false on conflict.
    let is_new: bool = row.try_get("is_new_insert")?;

    let mut komponenten = Vec::new();
    let mut dispatched = 0usize;
    // The Kunde an Anmeldung names — read once, and only when one of the
    // components is registered at the NB.
    let kunde = if is_new && input.komponenten.iter().any(|k| input.meldet_an(k)) {
        Some(
            kunde_anmeldedaten(
                &mut *tx,
                customer_id,
                tenant,
                input.standort_adresse.as_ref(),
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("Kunde {customer_id} not found"))?,
        )
    } else {
        None
    };
    if is_new {
        for komp in &input.komponenten {
            let komp_id = insert_komponente(&mut *tx, actual_id, tenant, lf_mp_id, komp).await?;
            // Persist-before-dispatch: the registration intent commits with the
            // contract, so it survives a restart and can be retried.
            if input.meldet_an(komp)
                && let Some(malo_id) = &komp.malo_id
            {
                let gas = kunde
                    .as_ref()
                    .map_or(Ok(None), |kunde| {
                        komp.gas_anmeldung(
                            input.abrechnungszyklus.as_deref().unwrap_or("JAEHRLICH"),
                            kunde,
                        )
                    })
                    .map_err(|fehlend| {
                        anyhow::anyhow!(
                            "the Anmeldung NN 44001 of {malo_id} lacks: {}",
                            fehlend.join("; ")
                        )
                    })?;
                let strom = kunde
                    .as_ref()
                    .map_or(Ok(None), |kunde| komp.strom_anmeldung(kunde))
                    .map_err(|fehlend| {
                        anyhow::anyhow!(
                            "the Anmeldung 55001 of {malo_id} lacks: {}",
                            fehlend.join("; ")
                        )
                    })?;
                let task = outbound::lieferbeginn(
                    komp_id,
                    &komp.sparte,
                    malo_id,
                    komp.bilanzkreis.as_deref(),
                    komp.lieferbeginn,
                    strom.as_ref(),
                    gas.as_ref(),
                )?;
                if komp.kuendigung_beim_vorversorger.is_some()
                    && let Some(vv) = &komp.vorversorger
                {
                    // GPKE Teil 2 Kap. 1.2, S. 8: the Kündigung runs first, and
                    // the Anmeldung waits for its answer on the component.
                    let kuendigung = outbound::kuendigung_vorversorger(
                        komp_id,
                        &komp.sparte,
                        malo_id,
                        vv.mp_id.trim(),
                        komp.kuendigung_beim_vorversorger
                            .as_ref()
                            .map_or(komp.lieferbeginn, |k| k.zum),
                    );
                    sqlx::query(
                        "UPDATE vertragskomponenten
                            SET kuendigung_wartende_anmeldung = $2
                          WHERE id = $1",
                    )
                    .bind(komp_id)
                    .bind(&task.payload)
                    .execute(&mut *tx)
                    .await?;
                    if outbound::enqueue(&mut *tx, tenant, &kuendigung).await? {
                        dispatched += 1;
                    }
                } else if outbound::enqueue(&mut *tx, tenant, &task).await? {
                    dispatched += 1;
                }
            }
            komponenten.push(InsertedKomponente {
                id: komp_id,
                sparte: komp.sparte.clone(),
                malo_id: komp.malo_id.clone(),
                melo_id: komp.melo_id.clone(),
                nb_mp_id: komp.nb_mp_id.clone(),
                lieferbeginn: komp.lieferbeginn,
            });
        }
        if online.is_none() {
            let created = crate::events::SupplyCreated::new(
                actual_id,
                &vertrags_nr,
                row.try_get("created_at")?,
                &komponenten,
            )?;
            let ce = crate::events::typed_event(actual_id, tenant, &created)?
                .with_partition_key(actual_id.to_string())
                .extension("causationid", id.to_string());
            mako_service::outbox::enqueue(&mut *tx, &ce).await?;
        }
        if input.vertragsart.as_deref() == Some("ERSATZVERSORGUNG") {
            ersatzversorgung_begonnen(&mut *tx, tenant, actual_id, input, &komponenten).await?;
        }
        if dispatched > 0 {
            sqlx::query(
                "UPDATE versorgungsvertraege SET status='IN_BEARBEITUNG', updated_at=now()
                 WHERE id=$1 AND tenant=$2 AND status='ANGELEGT'",
            )
            .bind(actual_id)
            .bind(tenant)
            .execute(&mut *tx)
            .await?;
        }
    }
    Ok(InsertedVertrag {
        id: actual_id,
        vertrags_nr,
        is_new,
        komponenten,
        dispatched,
    })
}

/// The contract an event names, with the references its creator knows it by.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn vertragsbezug(
    conn: &mut sqlx::PgConnection,
    vertrag_id: Uuid,
    tenant: &str,
) -> Result<crate::events::Vertragsbezug> {
    Ok(sqlx::query_as(
        "SELECT v.id AS vertrag_id, v.vertrags_nr, v.customer_id, v.erp_contract_id,
                (SELECT b.bestellreferenz FROM bestellungen b
                  WHERE b.vertrag_id = v.id AND b.tenant = v.tenant LIMIT 1) AS bestellreferenz
           FROM versorgungsvertraege v WHERE v.id = $1 AND v.tenant = $2",
    )
    .bind(vertrag_id)
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await?)
}

/// `de.mako.vertrag.ersatzversorgung.begonnen` for each supply component of a
/// new Ersatzversorgung, in its transaction.
async fn ersatzversorgung_begonnen(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    vertrag_id: Uuid,
    input: &CreateVersorgungsvertragInput,
    komponenten: &[InsertedKomponente],
) -> Result<()> {
    let vertrag = vertragsbezug(&mut *conn, vertrag_id, tenant).await?;
    // The name as the Kunde holds it — from the NB's `NAD+Z67` where the
    // contract was opened from a 55013.
    let kunde_name: Option<String> = sqlx::query_scalar(
        "SELECT NULLIF(COALESCE(geschaeftspartner->>'organisationsname',
                                trim(concat_ws(' ', geschaeftspartner->>'vorname',
                                                    geschaeftspartner->>'nachname'))), '')
           FROM kunden WHERE id = $1 AND tenant = $2",
    )
    .bind(vertrag.customer_id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let ende = input
        .vertragsende
        .unwrap_or_else(|| crate::domain::add_months(input.vertragsbeginn, 3));
    for k in komponenten {
        let payload = crate::events::ErsatzversorgungBegonnen {
            vertrag: vertrag.clone(),
            komponente: crate::events::Komponentenbezug {
                komp_id: k.id,
                sparte: k.sparte.clone(),
                malo_id: k.malo_id.clone(),
                lieferbeginn: k.lieferbeginn.to_string(),
            },
            ende: ende.to_string(),
            kunde_name: kunde_name.clone(),
            quelle: input.eog_quelle.unwrap_or("api").to_owned(),
        };
        let ce = crate::events::typed_event(
            vertrag_id,
            tenant,
            &crate::events::EmergencySupplyStarted::from(payload),
        )?
        .with_partition_key(vertrag_id.to_string())
        .extension("causationid", vertrag_id.to_string());
        mako_service::outbox::enqueue(&mut *conn, &ce).await?;
    }
    Ok(())
}

async fn insert_komponente(
    conn: &mut sqlx::PgConnection,
    vertrag_id: Uuid,
    tenant: &str,
    lf_mp_id: &str,
    k: &CreateKomponenteInput,
) -> Result<Uuid> {
    if let Some(bk) = k.bilanzkreis.as_deref() {
        crate::domain::pruefe_bilanzkreis(&k.sparte, bk).map_err(anyhow::Error::msg)?;
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO vertragskomponenten
         (id,vertrag_id,tenant,sparte,malo_id,melo_id,lf_mp_id,nb_mp_id,bilanzkreis,
          lieferbeginn,lieferende,jahresverbrauch_kwh,fulfillment_data,
          lieferbeginn_anlass,netznutzungsvertrag,netznutzung_zahler,gemeinderabatt_prozent,
          enfg_grundlage,enfg_grund,
          vorversorger_mp_id,vorversorger_kundennummer,vollmacht_erteilt_am,vollmacht_referenz,
          kuendigung_status,kuendigung_zum,sharing_community_id)
         SELECT $1,$2,v.tenant,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,
                $19,$20,$21,$22,$23,$24,$25
         FROM versorgungsvertraege v WHERE v.id=$2",
    )
    .bind(id)
    .bind(vertrag_id)
    .bind(&k.sparte)
    .bind(&k.malo_id)
    .bind(&k.melo_id)
    .bind(lf_mp_id)
    .bind(&k.nb_mp_id)
    .bind(&k.bilanzkreis)
    .bind(k.lieferbeginn)
    .bind(k.lieferende)
    .bind(k.jahresverbrauch_kwh)
    .bind(&k.fulfillment_data)
    .bind(k.lieferbeginn_anlass.map(domain::Lieferbeginnanlass::as_db))
    .bind(k.netznutzungsvertrag.map(|v| v.as_str()))
    .bind(k.netznutzung_zahler.map(|z| z.as_str()))
    .bind(k.gemeinderabatt_prozent)
    .bind(&k.enfg_grundlage)
    .bind(&k.enfg_grund)
    .bind(k.vorversorger.as_ref().map(|v| v.mp_id.trim()))
    .bind(
        k.vorversorger
            .as_ref()
            .and_then(|v| v.kundennummer.as_deref()),
    )
    .bind(
        k.vorversorger
            .as_ref()
            .and_then(|v| v.vollmacht.as_ref())
            .map(|v| v.erteilt_am),
    )
    .bind(
        k.vorversorger
            .as_ref()
            .and_then(|v| v.vollmacht.as_ref())
            .map(|v| v.referenz.as_str()),
    )
    .bind(
        k.kuendigung_beim_vorversorger
            .as_ref()
            .map(|_| crate::kuendigung_vorversorger::KuendigungStatus::Ausstehend.as_db()),
    )
    .bind(k.kuendigung_beim_vorversorger.as_ref().map(|kv| kv.zum))
    .bind(k.sharing_community_id.as_deref())
    .execute(&mut *conn)
    .await?;
    // The product a component starts on is its first valid-time slice. Written
    // in the same transaction, so a component never exists without one.
    crate::pg::produkte::open_initial(&mut *conn, tenant, id, &k.product_code, k.lieferbeginn)
        .await?;
    if let Some(s) = &k.sect14a {
        let module = s.pruefe(&k.sparte).map_err(|e| anyhow::anyhow!(e.code()))?;
        crate::pg::sect14a::open_initial(&mut *conn, tenant, id, &module, k.lieferbeginn).await?;
    }
    Ok(id)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_vertrag(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
) -> Result<Option<VersorgungsvertragRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM versorgungsvertraege WHERE id=$1 AND tenant=$2")
            .bind(id)
            .bind(tenant)
            .fetch_optional(pool)
            .await?,
    )
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_komponenten(
    executor: impl sqlx::PgExecutor<'_>,
    vertrag_id: Uuid,
) -> Result<Vec<VertragskomponenteRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM vertragskomponenten WHERE vertrag_id=$1 ORDER BY created_at")
            .bind(vertrag_id)
            .fetch_all(executor)
            .await?,
    )
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_komponente(pool: &PgPool, id: Uuid) -> Result<Option<VertragskomponenteRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM vertragskomponenten WHERE id=$1")
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_offene_vertraege(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> Result<Vec<VersorgungsvertragRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM versorgungsvertraege
         WHERE tenant=$1 AND status IN ('ANGELEGT','IN_BEARBEITUNG','TEILERFUELLUNG','AKTIV','GEKÜNDIGT')
         ORDER BY created_at LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// The contracts a caller's own reference names, in any status: its
/// `erp_contract_id`, or the `bestellreferenz` of the order they came from.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_vertraege_by_referenz(
    pool: &PgPool,
    tenant: &str,
    erp_contract_id: Option<&str>,
    bestellreferenz: Option<&str>,
) -> Result<Vec<VersorgungsvertragRow>> {
    Ok(sqlx::query_as(
        "SELECT v.* FROM versorgungsvertraege v
          WHERE v.tenant = $1
            AND ($2::text IS NULL OR v.erp_contract_id = $2)
            AND ($3::text IS NULL OR EXISTS (
                    SELECT 1 FROM bestellungen b
                     WHERE b.vertrag_id = v.id AND b.tenant = v.tenant
                       AND b.bestellreferenz = $3))
          ORDER BY v.created_at",
    )
    .bind(tenant)
    .bind(erp_contract_id)
    .bind(bestellreferenz)
    .fetch_all(pool)
    .await?)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_vertraege_by_kunde(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Vec<VersorgungsvertragRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM versorgungsvertraege WHERE customer_id=$1 AND tenant=$2
         ORDER BY vertragsbeginn DESC",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

/// Contracts with a Kündigung whose Lieferende is still ahead.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_pending_kuendigungen(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> Result<Vec<VersorgungsvertragRow>> {
    Ok(sqlx::query_as(
        r"SELECT * FROM versorgungsvertraege
          WHERE tenant = $1
            AND status = 'GEKÜNDIGT'
            AND (kuendigung_zum IS NULL OR kuendigung_zum >= heute())
          ORDER BY kuendigung_zum ASC NULLS LAST
          LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// All MaLos a customer currently has supply at.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_aktive_malo_ids(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT k.malo_id FROM vertragskomponenten k
         JOIN versorgungsvertraege v ON v.id = k.vertrag_id
         WHERE v.customer_id=$1 AND v.tenant=$2
           AND k.status IN ('AKTIV','BESTAETIGT')
           AND k.malo_id IS NOT NULL",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(m,)| m).collect())
}

/// The active Versorgungsvertrag delivering to a MaLo, with its component.
///
/// The lookup `billingd` uses to put § 40 Abs. 1 EnWG contract facts on the
/// invoice. Newest active contract wins when a MaLo re-contracted within the
/// tenant.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_vertrag_by_malo(
    pool: &PgPool,
    malo_id: &str,
    tenant: &str,
) -> Result<Option<(VersorgungsvertragRow, VertragskomponenteRow)>> {
    // The billable predicate, shared with the price feed and the recipient
    // lookup — see [`KOMPONENTE_BILLABLE`]. This is the answer `billingd` puts
    // the § 40 Abs. 1 facts *and* the BG-7 recipient on, so a narrower list
    // here than the one that decides whether a period is priced produced
    // exactly the document that has a price and no addressee.
    let vertrag: Option<VersorgungsvertragRow> =
        sqlx::query_as(mako_service::sql::dynamic(format!(
            "SELECT v.* FROM versorgungsvertraege v
         JOIN vertragskomponenten k ON k.vertrag_id = v.id
         WHERE k.malo_id=$1 AND v.tenant=$2
           AND v.status IN {VERTRAG_BILLABLE}
           AND k.status IN {KOMPONENTE_BILLABLE}
         ORDER BY v.vertragsbeginn DESC LIMIT 1"
        )))
        .bind(malo_id)
        .bind(tenant)
        .fetch_optional(pool)
        .await?;
    let Some(vertrag) = vertrag else {
        return Ok(None);
    };
    // The same status filter as the contract lookup. Without it a later
    // ABGELEHNT/STORNIERT retry row for the same MaLo won the ORDER BY and fed
    // billingd the § 40 facts of a component that never went into supply.
    let komponente: Option<VertragskomponenteRow> =
        sqlx::query_as(mako_service::sql::dynamic(format!(
            "SELECT * FROM vertragskomponenten
         WHERE vertrag_id=$1 AND malo_id=$2
           AND status IN {KOMPONENTE_BILLABLE}
         ORDER BY created_at DESC LIMIT 1"
        )))
        .bind(vertrag.id)
        .bind(malo_id)
        .fetch_optional(pool)
        .await?;
    Ok(komponente.map(|k| (vertrag, k)))
}

/// At most two billable components overlapping the requested interval. Two
/// candidates are sufficient to refuse an ambiguous issuer or customer.
#[must_use = "a failed lookup cannot establish a supply"]
pub async fn supply_components(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: Option<&str>,
    from: Date,
    to: Date,
) -> sqlx::Result<Vec<VertragskomponenteRow>> {
    sqlx::query_as(mako_service::sql::dynamic(format!(
        "SELECT k.* FROM vertragskomponenten k
           JOIN versorgungsvertraege v ON v.id = k.vertrag_id AND v.tenant = k.tenant
          WHERE k.tenant = $1 AND k.malo_id = $2 AND ($3::text IS NULL OR k.lf_mp_id = $3)
            AND k.lieferbeginn <= $5 AND (k.lieferende IS NULL OR k.lieferende >= $4)
            AND k.status IN {KOMPONENTE_BILLABLE} AND v.status IN {VERTRAG_BILLABLE}
          LIMIT 2"
    )))
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .bind(from)
    .bind(to)
    .fetch_all(executor)
    .await
}

/// One active supply component with its contract's § 40b billing cadence —
/// the unit of work for billingd's billing-run worker.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct BillingCandidateRow {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub nb_mp_id: Option<String>,
    pub sparte: String,
    /// § 40b EnWG cadence chosen on the contract.
    pub abrechnungszyklus: String,
    pub vertragsbeginn: Date,
    pub vertragsende: Option<Date>,
    pub lieferbeginn: Date,
    pub lieferende: Option<Date>,
    /// Supply has ended (`BEENDET`): the period up to `lieferende` is owed a
    /// Schlussrechnung.
    pub beendet: bool,
}

/// How long an ended supply stays in the billing feed: twelve weeks, twice the
/// § 40c Abs. 2 EnWG six weeks. A Schlussrechnung the run could not issue by
/// then is a recorded stuck period in billingd, which keeps it visible after
/// the feed drops it.
pub const ENDED_SUPPLY_WINDOW_DAYS: i32 = 84;

/// All supply components billingd's scheduled run bills (§ 40b EnWG).
///
/// A component is in supply from the moment the MaKo Lieferbeginn is confirmed.
/// `BESTAETIGT` is that state — nothing ever promotes it to `AKTIV` — so
/// requiring `AKTIV` alone left the § 40b billing feed permanently empty. Every
/// other reader already accepts both.
///
/// A component whose supply has ended (`BEENDET`) stays in the feed, flagged
/// `beendet`, for [`ENDED_SUPPLY_WINDOW_DAYS`] after its `lieferende` — also
/// under a contract `close_due_supply` already set `ABGELAUFEN` — because the
/// period that ends with the supply is owed an Abschlussrechnung (§ 40c Abs. 2
/// Satz 1 EnWG) and only the run issues one unasked. vertragd cannot see
/// billingd's records, so billingd decides whether it already exists.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_billing_candidates(
    pool: &PgPool,
    tenant: &str,
) -> Result<Vec<BillingCandidateRow>> {
    let today = mako_fristen::heute();
    billing_candidates_in_window(
        pool,
        tenant,
        today - time::Duration::days(i64::from(ENDED_SUPPLY_WINDOW_DAYS)),
        today,
    )
    .await
}

/// Active supplies and ended components inside the inclusive recovery window.
pub async fn billing_candidates_in_window(
    pool: &PgPool,
    tenant: &str,
    from: Date,
    through: Date,
) -> Result<Vec<BillingCandidateRow>> {
    Ok(sqlx::query_as::<_, BillingCandidateRow>(
        "SELECT k.malo_id, k.lf_mp_id, k.nb_mp_id, k.sparte,
                v.abrechnungszyklus, v.vertragsbeginn, v.vertragsende,
                k.lieferbeginn, k.lieferende, (k.status = 'BEENDET') AS beendet
         FROM versorgungsvertraege v
         JOIN vertragskomponenten k ON k.vertrag_id = v.id
         WHERE v.tenant = $1
           AND k.malo_id IS NOT NULL
           AND (
                (v.status IN ('TEILERFUELLUNG','AKTIV','GEKÜNDIGT')
                 AND k.status IN ('AKTIV','BESTAETIGT'))
             OR (v.status IN ('TEILERFUELLUNG','AKTIV','GEKÜNDIGT','ABGELAUFEN')
                 AND k.status = 'BEENDET'
                 AND k.lieferende IS NOT NULL
                 AND k.lieferende BETWEEN $2 AND $3)
           )
         ORDER BY k.malo_id",
    )
    .bind(tenant)
    .bind(from)
    .bind(through)
    .fetch_all(pool)
    .await?)
}

/// Per-MaLo summary for a B2B portfolio overview.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PortfolioItemRow {
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    pub standort_bezeichnung: Option<String>,
    pub sparte: String,
    pub malo_id: Option<String>,
    /// `None` for a component whose supply has not started yet.
    pub product_code: Option<String>,
    pub lieferbeginn: Date,
    pub lieferende: Option<Date>,
    pub status: String,
    pub vertrag_status: String,
    /// `SONDERVERTRAG`, `GRUNDVERSORGUNG`, … — what the contract is, which a
    /// product code does not say.
    pub vertragsart: String,
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_portfolio_by_kunde(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Vec<PortfolioItemRow>> {
    Ok(sqlx::query_as::<_, PortfolioItemRow>(
        r"SELECT k.vertrag_id, v.vertrags_nr, v.standort_bezeichnung,
                 k.sparte, k.malo_id, p.product_code,
                 k.lieferbeginn, k.lieferende, k.status,
                 v.status AS vertrag_status, v.vertragsart
          FROM vertragskomponenten k
          JOIN versorgungsvertraege v ON v.id = k.vertrag_id
          LEFT JOIN LATERAL (
              SELECT product_code FROM komponenten_produkte
               WHERE komp_id = k.id AND gueltig_von <= heute()
                 AND (gueltig_bis IS NULL OR gueltig_bis > heute())
               LIMIT 1
          ) p ON TRUE
          WHERE v.customer_id = $1 AND v.tenant = $2
            AND k.status IN ('AKTIV','BESTAETIGT','ANGEMELDET')
          ORDER BY v.standort_bezeichnung, k.sparte",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

// ── Status transitions ────────────────────────────────────────────────────────

/// Statuses a Versorgungsvertrag never leaves.
///
/// A late or replayed MaKo outcome re-derives the contract status from its
/// components, and that derivation knows nothing about a Kündigung or a
/// Stornierung, and would return AKTIV for a contract that has ended. Terminal
/// states are therefore not overwritten.
const VERTRAG_TERMINAL: &str = "('GEKÜNDIGT','ABGELAUFEN','STORNIERT','WIDERRUFEN')";

/// Statuses a Vertragskomponente never leaves.
///
/// A replayed rejection must not flip a confirmed or ended component to
/// ABGELEHNT: that takes it out of the billing feed retroactively.
const KOMPONENTE_TERMINAL: &str = "('BEENDET','ABGELEHNT','STORNIERT')";

/// Component statuses a period may be **billed** for.
///
/// Everything except the two that say no supply happened: `ABGELEHNT` (the
/// Netzbetreiber refused the Anmeldung) and `STORNIERT` (the contract was
/// withdrawn). `BEENDET` stays in — a Schlussrechnung is issued after supply
/// ends, and the closing invoice is the one that most needs a customer.
///
/// # Why it is a constant
///
/// Two queries ask this question: [`crate::pg::malo_slices`], the product/price
/// feed `billingd` bills from, and `fetch_rechnungsempfaenger_by_malo`, who the
/// invoice is addressed to. They have to agree, because a status either query
/// admits alone is a priced period with no Leistungsempfänger — and
/// § 14 Abs. 4 Nr. 1 UStG names the Leistungsempfänger while EN 16931 makes
/// BT-44 mandatory, so `billingd` has nothing to put there.
///
/// One predicate, both queries: if a period can be billed, the party it is
/// billed to is on the same component.
pub(crate) const KOMPONENTE_BILLABLE: &str =
    "('ANGELEGT','ANGEMELDET','BESTAETIGT','AKTIV','BEENDET')";

/// Contract statuses whose components may be billed.
///
/// The mirror of [`KOMPONENTE_BILLABLE`] one level up: `derive_vertrag_status`
/// maps an all-`ANGELEGT` contract to `ANGELEGT` and a dispatched one to
/// `IN_BEARBEITUNG`, and both were missing from the buyer lookup — which is
/// what made the *first* invoice of every new supply relationship the
/// unaddressed one.
pub(crate) const VERTRAG_BILLABLE: &str =
    "('ANGELEGT','IN_BEARBEITUNG','TEILERFUELLUNG','AKTIV','GEKÜNDIGT','ABGELAUFEN')";

/// # Errors
///
/// Propagates storage errors.
pub async fn update_vertrag_status(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    tenant: &str,
    status: &str,
) -> Result<bool> {
    // Only the expiry worker can commit a supply end together with its outbox event.
    if status == "ABGELAUFEN" {
        return Ok(false);
    }
    let updated = sqlx::query(mako_service::sql::dynamic(format!(
        "UPDATE versorgungsvertraege SET status=$1, updated_at=now(),
         completed_at = CASE WHEN $1 = 'STORNIERT' THEN now() ELSE completed_at END
         WHERE id=$2 AND tenant=$3 AND status <> $1
           AND (status NOT IN {VERTRAG_TERMINAL} OR $1 IN {VERTRAG_TERMINAL})
           -- a withdrawn contract stays withdrawn (§ 355 BGB); no NB answer
           -- or closing worker moves it on
           AND status NOT IN ('WIDERRUFEN','ABGELAUFEN')"
    )))
    .bind(status)
    .bind(id)
    .bind(tenant)
    .execute(executor)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn update_komponente_status(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    status: &str,
    mako_process_id: Option<&str>,
    malo_id: Option<&str>,
    erc: Option<&str>,
    reason: Option<&str>,
) -> Result<bool> {
    // Follow-up writes preserve the rejection detail shown to the customer.
    let updated = sqlx::query(mako_service::sql::dynamic(format!(
        "UPDATE vertragskomponenten SET status=$1, updated_at=now(),
         mako_process_id=COALESCE($2,mako_process_id),
         malo_id=COALESCE($3,malo_id),
         abgelehnt_erc=COALESCE($4,abgelehnt_erc),
         abgelehnt_reason=COALESCE($5,abgelehnt_reason)
         WHERE id=$6 AND status NOT IN {KOMPONENTE_TERMINAL}"
    )))
    .bind(status)
    .bind(mako_process_id)
    .bind(malo_id)
    .bind(erc)
    .bind(reason)
    .bind(id)
    .execute(executor)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// Record the day a component's supply ends.
///
/// Future and current-day supply stays billable through its inclusive Lieferende.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn schedule_lieferende(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    lieferende: Date,
) -> Result<()> {
    sqlx::query(mako_service::sql::dynamic(format!(
        "UPDATE vertragskomponenten
         SET lieferende = $2,
             status = CASE WHEN $2 < heute() THEN 'BEENDET' ELSE status END,
             updated_at = now()
         WHERE id=$1 AND status NOT IN {KOMPONENTE_TERMINAL}"
    )))
    .bind(id)
    .bind(lieferende)
    .execute(executor)
    .await?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ClosedSupply {
    pub withdrawn: bool,
    pub previous_status: String,
    pub client_reference: Option<String>,
    pub malo_id: Option<String>,
    pub id: Uuid,
    pub vertrags_nr: String,
    pub lieferende: Date,
    pub sparten: Vec<String>,
}

/// Close contracts whose last actual supply has ended, in the outbox transaction.
///
/// # Errors
///
/// Propagates storage errors.
pub(crate) async fn close_due_supply(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
) -> Result<Vec<ClosedSupply>> {
    sqlx::query(
        "UPDATE vertragskomponenten
            SET status = 'BEENDET', updated_at = now()
          WHERE tenant = $1
            AND status IN ('AKTIV','BESTAETIGT')
            AND lieferende IS NOT NULL
            AND lieferende < heute()",
    )
    .bind(tenant)
    .execute(&mut **tx)
    .await?;

    Ok(sqlx::query_as(
        "WITH ended AS (
               SELECT vertrag_id, max(lieferende) FILTER (WHERE status='BEENDET') AS lieferende,
                      array_agg(DISTINCT sparte) FILTER (WHERE status='BEENDET') AS sparten,
                      CASE WHEN count(DISTINCT malo_id)=1 AND bool_and(malo_id IS NOT NULL) THEN min(malo_id) END AS malo_id
                 FROM vertragskomponenten WHERE tenant=$1 GROUP BY vertrag_id
               HAVING bool_or(status='BEENDET') AND bool_and(status IN ('BEENDET','ABGELEHNT','STORNIERT'))
                  AND max(lieferende) FILTER (WHERE status='BEENDET') < heute()
           ), due AS (
               SELECT v.id, v.status AS previous_status, e.lieferende,e.sparten,e.malo_id
                 FROM versorgungsvertraege v JOIN ended e ON v.id=e.vertrag_id
                WHERE v.tenant=$1 AND v.completed_at IS NULL AND (
                      v.status IN ('ANGELEGT','IN_BEARBEITUNG','AKTIV','TEILERFUELLUNG','GEKÜNDIGT')
                      OR (v.status='WIDERRUFEN' AND EXISTS (
                          SELECT 1 FROM widerrufe w WHERE w.tenant=v.tenant AND w.vertrag_id=v.id
                              AND w.rechtzeitig AND w.wirkung='LIEFERENDE')))
                ORDER BY v.id FOR UPDATE OF v
           )
           UPDATE versorgungsvertraege v SET status=CASE WHEN due.previous_status='WIDERRUFEN' THEN 'WIDERRUFEN' ELSE 'ABGELAUFEN' END,
                  completed_at=now(),updated_at=now()
             FROM due WHERE v.id=due.id AND v.tenant=$1
           RETURNING v.id,v.vertrags_nr,due.lieferende,due.sparten,due.malo_id,due.previous_status,
               (due.previous_status='WIDERRUFEN') AS withdrawn,
               (SELECT b.bestellreferenz FROM bestellungen b WHERE b.tenant=v.tenant AND b.vertrag_id=v.id) AS client_reference",
    )
    .bind(tenant)
    .fetch_all(&mut **tx)
    .await?)
}

/// Recompute a contract's status from its components' statuses.
///
/// The order of the arms is the semantics: a contract with any supply running
/// is live, whatever else happened around it; one where every commodity was
/// rejected never came into being; one where every commodity has ended is over.
#[must_use]
pub fn derive_vertrag_status(komponenten: &[VertragskomponenteRow]) -> &'static str {
    if komponenten.is_empty() {
        return "ANGELEGT";
    }
    let mut aktiv = 0;
    let mut offen = 0;
    let mut abgelehnt = 0;
    let mut beendet = 0;
    let mut storniert = 0;
    for k in komponenten {
        match k.status.as_str() {
            "AKTIV" | "BESTAETIGT" => aktiv += 1,
            "ANGELEGT" | "ANGEMELDET" => offen += 1,
            "ABGELEHNT" => abgelehnt += 1,
            "BEENDET" => beendet += 1,
            _ => storniert += 1,
        }
    }
    match () {
        // Supply is running somewhere and something is still pending.
        () if aktiv > 0 && offen > 0 => "TEILERFUELLUNG",
        () if aktiv > 0 => "AKTIV",
        // Nothing runs and nothing is pending: how it ended decides which
        // terminal state it is.
        () if offen == 0 && beendet > 0 => "ABGELAUFEN",
        () if offen == 0 && abgelehnt > 0 => "ABGELEHNT",
        () if offen == 0 && storniert > 0 => "STORNIERT",
        // Something is still pending and nothing runs yet.
        () if komponenten.iter().any(|k| k.status == "ANGEMELDET") => "IN_BEARBEITUNG",
        () => "ANGELEGT",
    }
}

#[cfg(test)]
mod billable_predicate_tests {
    /// The three queries that decide "is this period billed, and to whom" must
    /// use the one constant.
    ///
    /// They did not, and the difference was invisible: `malo_slices` filtered
    /// on **nothing**, so a MaLo whose Anmeldung the Netzbetreiber had rejected
    /// was still priced; `fetch_rechnungsempfaenger_by_malo` and
    /// `fetch_vertrag_by_malo` demanded `AKTIV`/`BESTAETIGT`, so a contract
    /// that was filed but not yet confirmed was priced and addressed to nobody.
    /// A source scan, because the disagreement is between three SQL literals
    /// and nothing that compiles or runs can see it.
    #[test]
    fn every_billing_query_uses_the_shared_status_list() {
        for (file, src, needle) in [
            (
                "pg/produkte.rs",
                include_str!("produkte.rs"),
                "KOMPONENTE_BILLABLE",
            ),
            (
                "pg/kunden.rs",
                include_str!("kunden.rs"),
                "KOMPONENTE_BILLABLE",
            ),
            (
                "pg/vertraege.rs",
                include_str!("vertraege.rs"),
                "KOMPONENTE_BILLABLE",
            ),
        ] {
            assert!(
                src.contains(needle),
                "{file} must scope its billing query with {needle}"
            );
        }
        // And the constant still says what the doc comment claims: everything
        // but the two states in which no supply happened.
        for status in ["ANGELEGT", "ANGEMELDET", "BESTAETIGT", "AKTIV", "BEENDET"] {
            assert!(
                super::KOMPONENTE_BILLABLE.contains(status),
                "{status} is billable"
            );
        }
        for status in ["ABGELEHNT", "STORNIERT"] {
            assert!(
                !super::KOMPONENTE_BILLABLE.contains(status),
                "{status} means no supply took place"
            );
        }
    }
}

// ── Kündigung ─────────────────────────────────────────────────────────────────

/// What [`kuendige_vertrag`] did.
#[derive(Debug, Clone)]
pub struct KuendigungResult {
    /// Components whose Lieferende UTILMD was enqueued.
    pub dispatched: Vec<Uuid>,
    /// Components ended directly (no MaKo workflow).
    pub direkt_beendet: Vec<Uuid>,
}

/// Terminate a contract: record the Kündigung, end or de-register every live
/// component, and enqueue the Lieferende UTILMDs — atomically.
///
/// The whole termination is one transaction so a contract can never be
/// GEKÜNDIGT with its Lieferende un-dispatched, or vice versa. The contract's
/// `vertragsende` is set to the Kündigungstermin: it is what the § 40 Abs. 1
/// EnWG invoice facts, the expiry monitor and the portal all read, and leaving
/// it untouched meant a terminated contract still advertised its old term.
///
/// # Errors
///
/// Propagates storage errors. The caller has already validated the notice
/// period against [`domain::kuendigungsfrist`].
pub async fn kuendige_vertrag(
    tx: &mut sqlx::PgConnection,
    vertrag: &VersorgungsvertragRow,
    input: &KuendigungInput,
    eingang: Date,
) -> Result<KuendigungResult> {
    let result = beende_komponenten(&mut *tx, vertrag, input.lieferende, input.grund).await?;

    sqlx::query(
        "UPDATE versorgungsvertraege
            SET status = 'GEKÜNDIGT',
                vertragsende = $3,
                kuendigung_zum = $3,
                kuendigung_grund = $4,
                kuendigung_eingang = $5,
                -- A terminated contract must not silently renew itself while
                -- its notice period runs out.
                auto_renewal = false,
                notizen = COALESCE($6, notizen),
                updated_at = now()
          WHERE id = $1 AND tenant = $2",
    )
    .bind(vertrag.id)
    .bind(&vertrag.tenant)
    .bind(input.lieferende)
    .bind(input.grund.as_db())
    .bind(eingang)
    .bind(&input.bemerkung)
    .execute(&mut *tx)
    .await?;

    Ok(result)
}

/// End every live component of `vertrag` on `lieferende`: the Lieferende
/// UTILMD and the Schlussablesung for a component registered at the NB, a
/// direct end for any other. The supply half of a Kündigung, and the path a
/// Widerruf after Lieferbeginn takes.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn beende_komponenten(
    tx: &mut sqlx::PgConnection,
    vertrag: &VersorgungsvertragRow,
    lieferende: Date,
    grund: domain::Kuendigungsgrund,
) -> Result<KuendigungResult> {
    let komponenten: Vec<VertragskomponenteRow> =
        sqlx::query_as("SELECT * FROM vertragskomponenten WHERE vertrag_id=$1")
            .bind(vertrag.id)
            .fetch_all(&mut *tx)
            .await?;

    // The NB and the reading are told the day the supply ends at its
    // Tagesbeginn; `lieferende` is the last supplied day.
    let zum = mako_fristen::ende::LetzterTag::new(lieferende)
        .ende_zum()
        .ok_or_else(|| anyhow::anyhow!("lieferende {lieferende} has no following day"))?;
    let mut dispatched = Vec::new();
    let mut direkt_beendet = Vec::new();
    for k in komponenten
        .iter()
        .filter(|k| matches!(k.status.as_str(), "AKTIV" | "BESTAETIGT"))
    {
        match (k.is_mako(), k.malo_id.as_deref(), k.nb_mp_id.as_deref()) {
            (true, Some(malo_id), Some(_)) => {
                // The Schlussablesung is the LF's own obligation and does not
                // depend on the Lieferende reaching the NB, so it is its own
                // task — a processd outage must not cost the customer the
                // reading their Schlussrechnung is built from.
                let ablesung = outbound::ablesung(k.id, malo_id, &k.sparte, true, zum.tag());
                // Superseding, not plain enqueue: a Kündigung widerrufen and
                // re-issued to a different date must replace the reading order
                // it scheduled, not sit behind it.
                outbound::enqueue_superseding(&mut *tx, &vertrag.tenant, &ablesung).await?;
                let task = outbound::lieferende(k.id, &k.sparte, malo_id, zum, grund);
                // Superseding for the same reason: the key carries the date,
                // and a task for another date that is still queued is obsolete.
                outbound::enqueue_superseding(&mut *tx, &vertrag.tenant, &task).await?;
                // The component leaves supply on the agreed date either way;
                // the UTILMD tells the NB, it does not decide the contract.
                schedule_lieferende(&mut *tx, k.id, lieferende).await?;
                dispatched.push(k.id);
            }
            _ => {
                schedule_lieferende(&mut *tx, k.id, lieferende).await?;
                direkt_beendet.push(k.id);
            }
        }
    }

    Ok(KuendigungResult {
        dispatched,
        direkt_beendet,
    })
}

/// Record that the § 41 Abs. 8 Nr. 2 EnWG Textform confirmation went out.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn mark_kuendigung_bestaetigt(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    tenant: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE versorgungsvertraege
            SET kuendigungsbestaetigung_am = now(), updated_at = now()
          WHERE id = $1 AND tenant = $2 AND kuendigungsbestaetigung_am IS NULL",
    )
    .bind(id)
    .bind(tenant)
    .execute(executor)
    .await?;
    Ok(())
}

/// Revert a GEKÜNDIGT contract to AKTIV (Widerruf der Kündigung).
///
/// Valid only while the Lieferende is still ahead. Reverts exactly the
/// components this Kündigung ended — never one that ended for its own reasons,
/// possibly years earlier — and parks the `LIEFERENDE` UTILMD and
/// `ABLESUNG_ENDE` reading order it queued, in the caller's transaction. A
/// Lieferende that already left the queue is returned in [`WiderrufResult`].
///
/// # Errors
///
/// Refuses a contract that is not GEKÜNDIGT, or whose supply has already ended.
pub async fn widerruf_kuendigung(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    tenant: &str,
) -> Result<WiderrufResult> {
    let vertrag: Option<(String, Option<Date>)> = sqlx::query_as(
        "SELECT status, kuendigung_zum FROM versorgungsvertraege WHERE id = $1 AND tenant = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await?;

    let (status, zum) = vertrag.ok_or_else(|| anyhow::anyhow!("Vertrag {id} not found"))?;
    if status != "GEKÜNDIGT" {
        anyhow::bail!(
            "Kündigung Widerruf only allowed for GEKÜNDIGT contracts, current status: {status}"
        );
    }
    let heute = mako_fristen::heute();
    if let Some(zum) = zum
        && zum <= heute
    {
        anyhow::bail!(
            "Kündigung Widerruf only allowed before the Lieferende — supply ended on {zum}"
        );
    }

    // The Lieferende UTILMD and the Schlussablesung this Kündigung queued are
    // parked with it, as `storniere_vertrag_tx` parks its registration: left
    // armed, the worker de-registers a customer whose termination was
    // withdrawn. The dedupe key is released with the park, so a Kündigung
    // re-issued to the same date queues again instead of colliding with the
    // parked row. One already performed is reported, because only `processd`
    // (UTILMD) or `edmd` (reading order) can withdraw it now.
    let lieferende_bereits_versandt: Vec<Uuid> = sqlx::query_scalar(
        r"SELECT k.id FROM vertragskomponenten k
           WHERE k.vertrag_id = $1 AND k.tenant = $2
             AND k.lieferende IS NOT NULL AND k.lieferende > heute()
             AND EXISTS (
                 SELECT 1 FROM event_outbox o
                  WHERE o.kind = 'command' AND o.ce_type = 'LIEFERENDE'
                    AND o.delivered_at IS NOT NULL
                    AND starts_with(o.event_id, $2 || '/LIEFERENDE:' || k.id::text)
             )",
    )
    .bind(id)
    .bind(tenant)
    .fetch_all(&mut *conn)
    .await?;
    outbound::park(
        &mut *conn,
        tenant,
        id,
        &[
            outbound::TaskKind::Lieferende,
            outbound::TaskKind::AblesungEnde,
        ],
        true,
        "Kündigung widerrufen",
    )
    .await?;

    // Revert exactly what this Kündigung scheduled — components whose supply
    // has not run out yet. A component that ended for its own reasons, possibly
    // years earlier, must not be put back into supply with its lieferende
    // nulled.
    sqlx::query(
        "UPDATE vertragskomponenten
         SET status = 'AKTIV', lieferende = NULL, updated_at = now()
         WHERE vertrag_id = $1
           AND status IN ('AKTIV','BESTAETIGT','BEENDET')
           AND lieferende IS NOT NULL AND lieferende > heute()",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        "UPDATE versorgungsvertraege
         SET status = 'AKTIV', vertragsende = NULL,
             kuendigung_zum = NULL, kuendigung_grund = NULL,
             kuendigung_eingang = NULL, kuendigungsbestaetigung_am = NULL,
             updated_at = now()
         WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .execute(&mut *conn)
    .await?;

    Ok(WiderrufResult {
        withdrawn_on: heute,
        lieferende_bereits_versandt,
    })
}

/// What [`widerruf_kuendigung`] could not take back.
#[derive(Debug, Clone)]
pub struct WiderrufResult {
    /// Berlin date on which the withdrawal took effect.
    pub withdrawn_on: Date,
    /// Components whose Lieferende UTILMD had already left the queue — the
    /// NB has it, and only a Stornierung in `processd` withdraws it.
    pub lieferende_bereits_versandt: Vec<Uuid>,
}

/// Why [`storniere_vertrag_tx`] did not cancel.
#[derive(Debug)]
pub enum StornierungError {
    /// The contract is not `ANGELEGT` or `IN_BEARBEITUNG`: supply that runs
    /// is ended by a Kündigung, and an ended contract is not ended twice.
    NichtStornierbar,
    Storage(anyhow::Error),
}

impl std::fmt::Display for StornierungError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NichtStornierbar => f.write_str("the contract is not ANGELEGT or IN_BEARBEITUNG"),
            Self::Storage(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for StornierungError {}

impl StornierungError {
    /// The failure as a storage error, for a caller that has already
    /// established the contract's status under a lock.
    #[must_use]
    pub fn into_storage(self) -> anyhow::Error {
        match self {
            Self::Storage(e) => e,
            refusal @ Self::NichtStornierbar => anyhow::Error::new(refusal),
        }
    }
}

impl From<anyhow::Error> for StornierungError {
    fn from(e: anyhow::Error) -> Self {
        Self::Storage(e)
    }
}

impl From<sqlx::Error> for StornierungError {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e.into())
    }
}

/// What a contract's Stornierung left behind.
#[derive(Debug)]
pub struct Stornierung {
    /// The contract's stored status after it — what [`derive_vertrag_status`]
    /// gives its components, stored by [`update_vertrag_status`] as on the
    /// market's confirmed Stornierung of an Anmeldung: `STORNIERT`, or
    /// `ABGELEHNT` where the market had refused a component. Where a
    /// component's supply already ended the derived status is `ABGELAUFEN`,
    /// which only the closing worker stores, with its event — the contract
    /// keeps the status it had until then.
    pub status: String,
    /// The components it ended, each with the marks of the market processes
    /// still with their receivers ([`storno_marken`]).
    pub beendet: Vec<VertragskomponenteRow>,
    /// Every component of the contract, as the Stornierung left them.
    pub alle: Vec<VertragskomponenteRow>,
}

/// Cancel a contract that has not yet gone into supply, inside the caller's
/// transaction, recording `aktor` as the credential that did it. The caller
/// owes each ended component its announcement in that transaction.
///
/// The guard lives in SQL, not only in the handler, so no caller can bypass
/// it: a contract in AKTIV/TEILERFUELLUNG carries a confirmed MaKo
/// commitment, and cancelling it here would contradict the NB-confirmed
/// Lieferbeginn — that path is Kündigung, not Stornierung.
///
/// Only a component still waiting on its Anmeldung ends: one the market
/// already answered keeps that answer, so a refused component stays
/// `ABGELEHNT`, its order item stays `failed`, and the contract ends
/// `ABGELEHNT` rather than `STORNIERT`. The contract's status follows its
/// components ([`Stornierung::status`]).
///
/// An ended component holds nothing releasable: its Anmeldung and its
/// Kündigung beim Vorversorger still in the queue are parked, and the
/// Anmeldung held for the Kündigung's answer is dropped.
///
/// The Stornierung of a contract withdraws no market process. Each one of an
/// ended component that is with its receiver is marked ([`storno_marken`]) —
/// `storno_anmeldung` for the Anmeldung, `storno_kuendigung` for the
/// Kündigung beim Vorversorger, both where both are — and without the mark
/// the receiver's later answer meets a component nobody is waiting on.
///
/// # Errors
///
/// [`StornierungError::NichtStornierbar`] for a contract that is not
/// `ANGELEGT` or `IN_BEARBEITUNG`; storage errors otherwise.
pub async fn storniere_vertrag_tx(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
    tenant: &str,
    aktor: &str,
) -> Result<Stornierung, StornierungError> {
    // The guard and the actor in one statement, which also locks the contract
    // against the inbound answer for the rest of the transaction.
    let vorher: Option<String> = sqlx::query_scalar(
        "UPDATE versorgungsvertraege
            SET storniert_von = $3, storniert_am = now(), updated_at = now()
          WHERE id = $1 AND tenant = $2
            AND status IN ('ANGELEGT','IN_BEARBEITUNG')
          RETURNING status",
    )
    .bind(id)
    .bind(tenant)
    .bind(aktor)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(vorher) = vorher else {
        return Err(StornierungError::NichtStornierbar);
    };
    type Offen = (Uuid, bool, Option<String>, bool, bool);
    let offene: Vec<Offen> = sqlx::query_as(
        "SELECT id, mako_process_id IS NOT NULL, kuendigung_status,
                kuendigung_process_id IS NOT NULL, kuendigung_bestaetigt_zum IS NOT NULL
           FROM vertragskomponenten
          WHERE vertrag_id = $1 AND tenant = $2 AND status IN ('ANGELEGT','ANGEMELDET')
          ORDER BY created_at, id
            FOR UPDATE",
    )
    .bind(id)
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await?;
    let mut beendet = Vec::with_capacity(offene.len());
    for (komp_id, anmeldung_gesendet, kuendigung, kuendigung_gesendet, kuendigung_bestaetigt) in
        offene
    {
        let kuendigung = match kuendigung.as_deref() {
            None => None,
            Some(status) => Some(KuendigungStatus::from_db(status).ok_or_else(|| {
                anyhow::anyhow!("component {komp_id} carries kuendigung_status {status:?}")
            })?),
        };
        let marken = storno_marken(Marktlage {
            anmeldung_gesendet,
            kuendigung,
            kuendigung_gesendet,
            kuendigung_bestaetigt,
        });
        let row: VertragskomponenteRow = sqlx::query_as(
            "UPDATE vertragskomponenten
                SET status = 'STORNIERT', updated_at = now(),
                    kuendigung_wartende_anmeldung = NULL,
                    storno_anmeldung = $2, storno_kuendigung = $3
              WHERE id = $1
              RETURNING *",
        )
        .bind(komp_id)
        .bind(marken.anmeldung.map(StornoMarktprozess::as_db))
        .bind(marken.kuendigung.map(StornoMarktprozess::as_db))
        .fetch_one(&mut *tx)
        .await?;
        beendet.push(row);
    }
    let alle = list_komponenten(&mut *tx, id).await?;
    let abgeleitet = derive_vertrag_status(&alle);
    let status = if update_vertrag_status(&mut *tx, id, tenant, abgeleitet).await? {
        abgeleitet.to_owned()
    } else {
        vorher
    };
    // Neither message may leave the queue now: the customer cancelled before
    // supply began, so there is nothing to register, and a Kündigung sent
    // for it would end the old supply contract with no new one behind it.
    outbound::park(
        &mut *tx,
        tenant,
        id,
        &[
            outbound::TaskKind::Lieferbeginn,
            outbound::TaskKind::KuendigungVorversorger,
        ],
        false,
        "Vertrag storniert vor Lieferbeginn",
    )
    .await?;
    Ok(Stornierung {
        status,
        beendet,
        alle,
    })
}

/// Mark the Kündigung beim Vorversorger of a component that ended `STORNIERT`
/// other than by [`storniere_vertrag_tx`] — its held Anmeldung withdrawn, or
/// the Stornierung of its Anmeldung confirmed. The rule is the same
/// ([`storno_marken`]): a Kündigung still unanswered, or one whose
/// confirmation stands, ends the customer's old contract with no new one
/// behind it. The component is returned where a mark was set; the caller owes
/// the announcement in its transaction.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn storno_kuendigung_markieren(
    conn: &mut sqlx::PgConnection,
    komp_id: Uuid,
) -> Result<Option<VertragskomponenteRow>> {
    let lage: Option<(String, bool, bool)> = sqlx::query_as(
        "SELECT kuendigung_status, kuendigung_process_id IS NOT NULL,
                kuendigung_bestaetigt_zum IS NOT NULL
           FROM vertragskomponenten
          WHERE id = $1 AND status = 'STORNIERT' AND storno_kuendigung IS NULL
            AND kuendigung_status IS NOT NULL
            FOR UPDATE",
    )
    .bind(komp_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((status, kuendigung_gesendet, kuendigung_bestaetigt)) = lage else {
        return Ok(None);
    };
    let kuendigung = KuendigungStatus::from_db(&status).ok_or_else(|| {
        anyhow::anyhow!("component {komp_id} carries kuendigung_status {status:?}")
    })?;
    let marken = storno_marken(Marktlage {
        anmeldung_gesendet: false,
        kuendigung: Some(kuendigung),
        kuendigung_gesendet,
        kuendigung_bestaetigt,
    });
    let Some(marke) = marken.kuendigung else {
        return Ok(None);
    };
    Ok(sqlx::query_as(
        "UPDATE vertragskomponenten SET storno_kuendigung = $2, updated_at = now()
          WHERE id = $1 RETURNING *",
    )
    .bind(komp_id)
    .bind(marke.as_db())
    .fetch_optional(&mut *conn)
    .await?)
}

/// Move the mark of market process `vorgang` on a component the contract
/// ended to `stand` when its receiver answers
/// ([`StornoMarktprozess::bewegt_sich_nach`]). `false` when the component
/// carries no such mark or it already stands there or beyond, so a repeated
/// answer records nothing twice. The other process's mark is not touched.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn storno_marke_fortschreiben(
    conn: &mut sqlx::PgConnection,
    komp_id: Uuid,
    vorgang: Marktvorgang,
    stand: StornoMarktprozess,
) -> Result<bool> {
    let marken: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT storno_anmeldung, storno_kuendigung FROM vertragskomponenten
          WHERE id = $1 AND status = 'STORNIERT' FOR UPDATE",
    )
    .bind(komp_id)
    .fetch_optional(&mut *conn)
    .await?;
    let bisher = marken
        .and_then(|(anmeldung, kuendigung)| match vorgang {
            Marktvorgang::Anmeldung => anmeldung,
            Marktvorgang::KuendigungVorversorger => kuendigung,
        })
        .as_deref()
        .and_then(StornoMarktprozess::from_db);
    if !bisher.is_some_and(|bisher| bisher.bewegt_sich_nach(stand)) {
        return Ok(false);
    }
    let update = match vorgang {
        Marktvorgang::Anmeldung => sqlx::query(
            "UPDATE vertragskomponenten SET storno_anmeldung = $2, updated_at = now()
              WHERE id = $1",
        ),
        Marktvorgang::KuendigungVorversorger => sqlx::query(
            "UPDATE vertragskomponenten SET storno_kuendigung = $2, updated_at = now()
              WHERE id = $1",
        ),
    };
    update
        .bind(komp_id)
        .bind(stand.as_db())
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// Record processd's process on a component the contract ended while its
/// Anmeldung was being delivered, and mark that process `OFFEN`. `None`
/// unless the component is `STORNIERT` and names no Anmeldung yet.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn storno_anmeldung_nachtragen(
    executor: impl sqlx::PgExecutor<'_>,
    komp_id: Uuid,
    process_id: &str,
) -> Result<Option<VertragskomponenteRow>> {
    Ok(sqlx::query_as(
        "UPDATE vertragskomponenten
            SET mako_process_id = $2, storno_anmeldung = $3, updated_at = now()
          WHERE id = $1 AND status = 'STORNIERT' AND mako_process_id IS NULL
          RETURNING *",
    )
    .bind(komp_id)
    .bind(process_id)
    .bind(StornoMarktprozess::Offen.as_db())
    .fetch_optional(executor)
    .await?)
}

/// Record processd's process of a Kündigung beim Vorversorger on its
/// component. A component the contract ended while that Kündigung was being
/// delivered is marked `OFFEN` and returned: the Kündigung is with the old
/// supplier, so a person storniert it there.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn kuendigung_process_nachtragen(
    conn: &mut sqlx::PgConnection,
    komp_id: Uuid,
    process_id: &str,
) -> Result<Option<VertragskomponenteRow>> {
    sqlx::query(
        "UPDATE vertragskomponenten
            SET kuendigung_process_id = $2, updated_at = now()
          WHERE id = $1 AND kuendigung_process_id IS NULL",
    )
    .bind(komp_id)
    .bind(process_id)
    .execute(&mut *conn)
    .await?;
    Ok(sqlx::query_as(
        "UPDATE vertragskomponenten
            SET storno_kuendigung = $3, updated_at = now()
          WHERE id = $1 AND kuendigung_process_id = $2
            AND status = 'STORNIERT' AND storno_kuendigung IS NULL
            AND kuendigung_status = $4
          RETURNING *",
    )
    .bind(komp_id)
    .bind(process_id)
    .bind(StornoMarktprozess::Offen.as_db())
    .bind(KuendigungStatus::Ausstehend.as_db())
    .fetch_optional(&mut *conn)
    .await?)
}

// ── Tarifwechsel / Preisgarantie ─────────────────────────────────────────────

/// Store or replace the BO4E `Preisgarantie` for a contract.
///
/// Also updates `preisgarantie_bis`, which the Tarifwechsel guard reads without
/// loading the JSONB.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_preisgarantie(
    executor: impl sqlx::PgExecutor<'_>,
    vertrag_id: Uuid,
    tenant: &str,
    preisgarantie: &serde_json::Value,
    bis: Option<Date>,
) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE versorgungsvertraege
         SET preisgarantie = $3, preisgarantie_bis = $4, updated_at = now()
         WHERE id = $1 AND tenant = $2",
    )
    .bind(vertrag_id)
    .bind(tenant)
    .bind(preisgarantie)
    .bind(bis)
    .execute(executor)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_preisgarantie(
    pool: &PgPool,
    vertrag_id: Uuid,
    tenant: &str,
) -> Result<Option<serde_json::Value>> {
    Ok(sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT preisgarantie FROM versorgungsvertraege WHERE id=$1 AND tenant=$2",
    )
    .bind(vertrag_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?
    .flatten())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn komp(status: &str) -> VertragskomponenteRow {
        VertragskomponenteRow {
            id: Uuid::new_v4(),
            vertrag_id: Uuid::nil(),
            tenant: "t".into(),
            sparte: "STROM".into(),
            malo_id: None,
            melo_id: None,
            lf_mp_id: "LF".into(),
            nb_mp_id: None,
            bilanzkreis: None,
            lieferbeginn: date!(2026 - 01 - 01),
            lieferende: None,
            status: status.into(),
            mako_process_id: None,
            kuendigung_process_id: None,
            kuendigung_antwortcode: None,
            kuendigung_codeliste: None,
            storno_anmeldung: None,
            storno_kuendigung: None,
            abgelehnt_erc: None,
            abgelehnt_reason: None,
            ablese_auftrag_id: None,
            order_item_id: None,
            sharing_community_id: None,
            fulfillment_data: None,
        }
    }

    #[test]
    fn no_components_means_the_contract_is_only_angelegt() {
        assert_eq!(derive_vertrag_status(&[]), "ANGELEGT");
    }

    #[test]
    fn running_supply_makes_the_contract_aktiv() {
        assert_eq!(
            derive_vertrag_status(&[komp("BESTAETIGT"), komp("AKTIV")]),
            "AKTIV"
        );
    }

    #[test]
    fn one_commodity_still_pending_is_teilerfuellung() {
        assert_eq!(
            derive_vertrag_status(&[komp("BESTAETIGT"), komp("ANGEMELDET")]),
            "TEILERFUELLUNG"
        );
    }

    #[test]
    fn a_rejection_beside_running_supply_does_not_end_the_contract() {
        assert_eq!(
            derive_vertrag_status(&[komp("BESTAETIGT"), komp("ABGELEHNT")]),
            "AKTIV"
        );
    }

    #[test]
    fn every_commodity_rejected_is_abgelehnt_not_storniert() {
        // A registration the NB refused is not a cancellation by the customer,
        // and the two are answered differently.
        assert_eq!(derive_vertrag_status(&[komp("ABGELEHNT")]), "ABGELEHNT");
    }

    #[test]
    fn every_commodity_ended_is_abgelaufen() {
        assert_eq!(
            derive_vertrag_status(&[komp("BEENDET"), komp("BEENDET")]),
            "ABGELAUFEN"
        );
    }

    #[test]
    fn an_ended_commodity_outweighs_a_rejected_one() {
        // Supply ran and then ended; that the second commodity was never
        // accepted does not turn the contract into a rejection.
        assert_eq!(
            derive_vertrag_status(&[komp("BEENDET"), komp("ABGELEHNT")]),
            "ABGELAUFEN"
        );
    }

    #[test]
    fn every_commodity_cancelled_is_storniert() {
        assert_eq!(derive_vertrag_status(&[komp("STORNIERT")]), "STORNIERT");
    }

    #[test]
    fn a_dispatched_registration_is_in_bearbeitung() {
        assert_eq!(
            derive_vertrag_status(&[komp("ANGEMELDET")]),
            "IN_BEARBEITUNG"
        );
    }
}
