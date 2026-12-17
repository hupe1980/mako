//! DSGVO Art. 15 access / Art. 20 portability and Art. 17 erasure.

use anyhow::Result;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    KundeRow, KundenIdentitaetRow, VersorgungsvertragRow, VertragskomponenteRow, kunden, vertraege,
};

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PartyErased {
    #[schemars(extend("const" = "erasure@1"))]
    profile: &'static str,
    subject: PartyReference,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    also_known_as: Vec<ContractAlias>,
    #[schemars(extend("const" = "request"))]
    basis: &'static str,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    erased_at: time::OffsetDateTime,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
struct PartyReference {
    #[schemars(extend("const" = "party"))]
    kind: &'static str,
    #[schemars(extend("const" = "mako"))]
    scheme: &'static str,
    #[schemars(with = "String", extend("format" = "uuid"))]
    id: Uuid,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
struct ContractAlias {
    #[schemars(extend("const" = "contract"))]
    kind: &'static str,
    #[schemars(extend("const" = "mako"))]
    scheme: &'static str,
    id: crate::events::ContractReference,
}

impl mako_service::EventPayload for PartyErased {
    const TYPE: &'static str = mako_events::vertrag::PARTY_ERASED;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:erasure:1");
}

/// Everything `vertragd` holds about one data subject.
#[derive(Debug, Serialize)]
pub struct GdprExportRow {
    pub kunde: KundeRow,
    pub person: Option<serde_json::Value>,
    pub zahlungsinformation: Option<serde_json::Value>,
    pub identitaeten: Vec<KundenIdentitaetRow>,
    pub vertraege: Vec<VersorgungsvertragRow>,
    pub komponenten: Vec<VertragskomponenteRow>,
}

/// DSGVO Art. 15 / Art. 20 — the complete record for one customer.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn gdpr_export(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Option<GdprExportRow>> {
    let Some(kunde) = kunden::fetch_kunde(pool, customer_id, tenant).await? else {
        return Ok(None);
    };
    // Every read propagates: an Auskunft that silently omits a category
    // because a query failed is worse than no answer at all.
    let person = kunden::fetch_person(pool, customer_id, tenant).await?;
    let zahlungsinformation = kunden::fetch_zahlungsinformation(pool, customer_id, tenant).await?;
    let identitaeten = kunden::list_identitaeten(pool, customer_id, tenant).await?;
    let vertraege = vertraege::list_vertraege_by_kunde(pool, customer_id, tenant).await?;
    let mut komponenten = Vec::new();
    for v in &vertraege {
        komponenten.extend(vertraege::list_komponenten(pool, v.id).await?);
    }
    Ok(Some(GdprExportRow {
        kunde,
        person,
        zahlungsinformation,
        identitaeten,
        vertraege,
        komponenten,
    }))
}

/// The outcome of an Art. 17 erasure request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErasureOutcome {
    /// The customer's personal data was pseudonymised.
    Anonymized { fields: Vec<String> },
    /// No such customer in this tenant.
    NotFound,
    /// Erasure does not apply yet, with the reason to give the data subject.
    Refused {
        grund: String,
        laufende_vertraege: Vec<String>,
    },
}

/// The fields this operation overwrites, in the order the audit log records
/// them.
const ANONYMIZED_FIELDS: &[&str] = &[
    "kunden.geschaeftspartner",
    "kunden.person",
    "kunden.zahlungsinformation",
    "kunden.umsatzsteuer_id",
    "kunden.electricity_reseller_evidence",
    "kunden.organisations_id",
    "kunden.kunden_nr",
    "kunden.erp_customer_id",
    "kunden.notizen",
    "kunden_identitaeten.oidc_sub",
    "kunden_identitaeten.email",
    "kunden_identitaeten.display_name",
    "kunden_identitaeten.standort_filter",
    "kunden.zustimmung_sonstige_erechnung",
    "kunden.edi_zustimmung",
    "kunden.edi_extrahierbar",
    "kunden.sepa_erlaubt",
    "kunden_identitaeten.eingeladen_am",
    "kunden_identitaeten.letzter_login",
    "kunden_identitaeten.aktiv",
    "rahmenvertraege.notizen",
    "versorgungsvertraege.standort_bezeichnung",
    "versorgungsvertraege.standort_adresse",
    "versorgungsvertraege.notizen",
];

/// DSGVO Art. 17 — pseudonymise every personal datum, keep the commercial
/// record.
///
/// # A running contract is not erasable
///
/// While supply is live the data is needed to perform the contract
/// (Art. 6 Abs. 1 lit. b DSGVO), so Art. 17 Abs. 1 lit. a does not apply and
/// Art. 17 Abs. 3 lit. b keeps what the § 41 EnWG obligations require. The
/// request is therefore refused with the contracts named, rather than silently
/// destroying the master data of a customer still being supplied and invoiced.
/// `force` exists for the cases where erasure applies regardless
/// (Art. 17 Abs. 1 lit. d unlawful processing) and demands a reason on record.
///
/// # What survives
///
/// The contract rows themselves: § 147 Abs. 3 AO keeps Handelsbriefe six years
/// and Buchungsbelege eight, and a contract that grounds bookings is the
/// latter. They are kept without the personal data that identified the party.
///
/// # Errors
///
/// Propagates storage errors. Everything below happens in one transaction, so a
/// half-pseudonymised customer is not a reachable state.
pub async fn anonymize_kunde(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    requested_by: &str,
    request_reason: Option<&str>,
    force: bool,
) -> Result<ErasureOutcome> {
    let mut tx = pool.begin().await?;

    if sqlx::query_scalar::<_, Uuid>("SELECT id FROM kunden WHERE id=$1 AND tenant=$2 FOR UPDATE")
        .bind(customer_id)
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Ok(ErasureOutcome::NotFound);
    }

    // The refusal and the outbox must describe the same locked set of contracts.
    let owned: Vec<(String, bool)> = sqlx::query_as(
        "SELECT vertrags_nr, status IN ('ANGELEGT','IN_BEARBEITUNG','TEILERFUELLUNG','AKTIV','GEKÜNDIGT')
           FROM versorgungsvertraege
          WHERE customer_id = $1 AND tenant = $2
          ORDER BY vertrags_nr FOR UPDATE",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await?;
    let laufend: Vec<_> = owned
        .iter()
        .filter(|(_, active)| *active)
        .map(|(nr, _)| nr.clone())
        .collect();
    if !laufend.is_empty() && !force {
        return Ok(ErasureOutcome::Refused {
            grund: "Die Daten sind zur Erfüllung laufender Lieferverträge erforderlich \
                    (Art. 6 Abs. 1 lit. b DSGVO); Art. 17 Abs. 1 lit. a DSGVO greift \
                    daher nicht. Nach Vertragsende ist die Löschung möglich."
                .to_owned(),
            laufende_vertraege: laufend,
        });
    }

    // Reuse the first audit ID as the pseudonym so a retry can distinguish
    // an already scrubbed party from personal data added since erasure.
    let audit_id = Uuid::new_v4();
    let first: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM anonymization_log WHERE tenant=$1 AND customer_id=$2
         ORDER BY anonymized_at, id LIMIT 1",
    )
    .bind(tenant)
    .bind(customer_id)
    .fetch_optional(&mut *tx)
    .await?;
    let anon_token = format!("anon:{}", first.unwrap_or(audit_id).simple());
    let customer = sqlx::query(
        r"UPDATE kunden
          SET erased_at = COALESCE(erased_at, clock_timestamp()),
              zustimmung_sonstige_erechnung = NULL,
              edi_zustimmung = NULL,
              edi_extrahierbar = NULL,
              sepa_erlaubt = false,
              geschaeftspartner  = jsonb_build_object(
                  '_typ', 'GESCHAEFTSPARTNER',
                  'name1', $3::TEXT
              ),
              person             = NULL,
              zahlungsinformation = NULL,
              umsatzsteuer_id    = NULL,
              stromwiederverkaeufer = false,
              electricity_reseller_evidence = '[]'::jsonb,
              organisations_id   = NULL,
              kunden_nr          = NULL,
              erp_customer_id    = NULL,
              notizen            = NULL,
              updated_at         = now()
          WHERE id = $1 AND tenant = $2 AND (
            erased_at IS NULL OR sepa_erlaubt
            OR num_nonnulls(zustimmung_sonstige_erechnung, edi_zustimmung, edi_extrahierbar) > 0
            OR geschaeftspartner IS DISTINCT FROM jsonb_build_object('_typ', 'GESCHAEFTSPARTNER', 'name1', $3::TEXT)
            OR num_nonnulls(person, zahlungsinformation, umsatzsteuer_id, organisations_id,
                            kunden_nr, erp_customer_id, notizen) > 0
            OR stromwiederverkaeufer OR electricity_reseller_evidence <> '[]'::jsonb)",
    )
    .bind(customer_id)
    .bind(tenant)
    .bind(&anon_token)
    .execute(&mut *tx)
    .await?;

    // The unique login constraint requires one pseudonym per identity.
    let identities = sqlx::query(
        r"UPDATE kunden_identitaeten
          SET oidc_sub     = 'anon:' || replace(gen_random_uuid()::TEXT, '-', ''),
              email        = NULL,
              display_name = NULL,
              standort_filter = NULL,
              eingeladen_am = NULL,
              letzter_login = NULL,
              aktiv        = FALSE,
              updated_at   = now()
          WHERE customer_id = $1 AND tenant = $2
            AND (aktiv OR oidc_sub !~ '^anon:[0-9a-f]{32}$'
                 OR num_nonnulls(email, display_name, standort_filter, eingeladen_am, letzter_login) > 0)",
    )
    .bind(customer_id)
    .bind(tenant)
    .execute(&mut *tx)
    .await?;

    let contracts = sqlx::query(
        r"UPDATE versorgungsvertraege
          SET standort_bezeichnung = NULL,
              standort_adresse = NULL,
              notizen          = NULL,
              updated_at       = now()
          WHERE customer_id = $1 AND tenant = $2
            AND num_nonnulls(standort_bezeichnung, standort_adresse, notizen) > 0",
    )
    .bind(customer_id)
    .bind(tenant)
    .execute(&mut *tx)
    .await?;

    let frameworks = sqlx::query(
        "UPDATE rahmenvertraege SET notizen = NULL, updated_at = now()
          WHERE customer_id = $1 AND tenant = $2 AND notizen IS NOT NULL",
    )
    .bind(customer_id)
    .bind(tenant)
    .execute(&mut *tx)
    .await?;

    if first.is_some()
        && [customer, identities, contracts, frameworks]
            .iter()
            .all(|row| row.rows_affected() == 0)
    {
        return Ok(ErasureOutcome::Anonymized {
            fields: ANONYMIZED_FIELDS.iter().map(|s| (*s).to_owned()).collect(),
        });
    }
    let erased_at = sqlx::query_scalar(
        r"INSERT INTO anonymization_log
          (tenant, customer_id, anonymized_fields, requested_by, request_reason, retention_basis, id, anonymized_at)
          VALUES ($1, $2, $3, $4, $5, $6, $7, clock_timestamp()) RETURNING anonymized_at",
    )
    .bind(tenant)
    .bind(customer_id)
    .bind(ANONYMIZED_FIELDS)
    .bind(requested_by)
    .bind(request_reason)
    .bind(
        "§ 147 Abs. 3 AO: Handelsbriefe 6 Jahre, Buchungsbelege 8 Jahre — \
         Vertragsdaten bleiben ohne Personenbezug erhalten",
    )
    .bind(audit_id)
    .fetch_one(&mut *tx)
    .await?;
    let event = crate::events::typed_event(
        audit_id,
        tenant,
        &PartyErased {
            profile: "erasure@1",
            subject: PartyReference {
                kind: "party",
                scheme: "mako",
                id: customer_id,
            },
            also_known_as: owned
                .into_iter()
                .map(|(number, _)| ContractAlias {
                    kind: "contract",
                    scheme: "mako",
                    id: crate::events::ContractReference::from_number(&number),
                })
                .collect(),
            basis: "request",
            erased_at,
        },
    )?
    .with_id(audit_id.to_string())
    .with_time(erased_at)
    .without_subject();
    mako_service::outbox::enqueue(&mut tx, &event).await?;

    tx.commit().await?;
    Ok(ErasureOutcome::Anonymized {
        fields: ANONYMIZED_FIELDS.iter().map(|s| (*s).to_owned()).collect(),
    })
}
