//! `account-holder@1`: who konto addresses a customer's bills to.
//!
//! konto needs the holder's name, address and delivery channel before the first
//! bill. vertragd holds them, so it states them per konto account, naming only
//! the contracts konto binds to that account, over REST with `Idempotency-Key`
//! equal to `client_reference` — never on the event bus, because the document
//! carries a person's name and address.
//!
//! The worker reconciles rather than queues: each round it derives the statement
//! from the customer and the bindings, and sends it when its content differs
//! from the last one konto acknowledged. A restart loses nothing, and a change
//! made while konto was unreachable is sent on the next round.
//!
//! The delivery channel is always `post`: vertragd records no consent to bills
//! by e-mail, and konto lets the holder choose e-mail in its portal, a choice
//! later statements do not override.

use std::collections::{BTreeMap, BTreeSet};

use mako_service::http::Upstream;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use time::Date;
use uuid::Uuid;

/// The customer data a statement is built from.
#[derive(Debug, Clone)]
pub struct Holder {
    /// vertragd's customer id; the stable `holder` identity.
    pub customer: Uuid,
    /// `B2C` or a `B2B_*` segment.
    pub kundentyp: String,
    /// The BO4E `Geschaeftspartner`.
    pub geschaeftspartner: Option<Value>,
    /// The VAT identification number, if recorded.
    pub umsatzsteuer_id: Option<String>,
}

/// Why no statement can be built: a fact `account-holder@1` requires is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unvollstaendig(pub &'static str);

/// The statement for `holder` covering `contracts`, without `client_reference`.
///
/// # Errors
///
/// [`Unvollstaendig`] names the first missing or malformed required fact.
pub fn statement(
    holder: &Holder,
    contracts: &BTreeSet<String>,
    valid_from: Date,
) -> Result<Value, Unvollstaendig> {
    use rubo4e::current::Geschaeftspartner;
    let gp: Geschaeftspartner = holder
        .geschaeftspartner
        .clone()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or(Unvollstaendig("geschaeftspartner"))?;
    let text = |v: &Option<String>, max: usize| {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= max)
            .map(str::to_owned)
    };

    let organisation = text(&gp.organisationsname, 200);
    let party = if let Some(name) = organisation.or_else(|| {
        (holder.kundentyp != "B2C")
            .then(|| {
                let person = [text(&gp.vorname, 100), text(&gp.nachname, 100)];
                let joined = person.into_iter().flatten().collect::<Vec<_>>().join(" ");
                (!joined.is_empty()).then_some(joined)
            })
            .flatten()
    }) {
        let mut org = json!({"kind": "organization", "name": name});
        if let Some(vat) = holder
            .umsatzsteuer_id
            .clone()
            .or_else(|| gp.umsatzsteuer_id.clone())
            .filter(|v| vat_id(v))
        {
            org["vat_id"] = json!(vat);
        }
        org
    } else {
        let family = text(&gp.nachname, 100).ok_or(Unvollstaendig("nachname"))?;
        let mut person = json!({"kind": "individual", "family_name": family});
        if let Some(given) = text(&gp.vorname, 100) {
            person["given_name"] = json!(given);
        }
        person
    };

    let adresse = gp.adresse.as_ref().ok_or(Unvollstaendig("adresse"))?;
    let mut address = json!({
        "street": text(&adresse.strasse, 100).ok_or(Unvollstaendig("adresse.strasse"))?,
        "postal_code": text(&adresse.postleitzahl, 10)
            .filter(|p| p.len() >= 3 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-'))
            .ok_or(Unvollstaendig("adresse.postleitzahl"))?,
        "city": text(&adresse.ort, 100).ok_or(Unvollstaendig("adresse.ort"))?,
        "country": adresse.landescode.map_or_else(|| "DE".to_owned(), |c| c.to_string()),
    });
    if let Some(number) = text(&adresse.hausnummer, 16) {
        address["house_number"] = json!(number);
    }
    if let Some(addition) =
        text(&adresse.adresszusatz, 100).or_else(|| text(&adresse.co_ergaenzung, 100))
    {
        address["addition"] = json!(addition);
    }

    let mut doc = json!({
        "profile": "account-holder@1",
        "producer": "mako",
        "holder": format!("mako:holder/{}", holder.customer),
        "party": party,
        "contracts": contracts,
        "postal_address": address,
        "delivery": {"channel": "post"},
        "language": "de",
        "valid_from": iso(valid_from),
    });
    let email = crate::pg::kunden::email_from_kontaktwege(gp.kontaktwege.as_deref())
        .filter(|e| e.len() <= 254 && e.contains('@'));
    if let Some(email) = email {
        doc["contact"] = json!({"email": email});
    }
    Ok(doc)
}

/// The content a statement asserts, without the day it applies from: a repeat
/// of the same holder on a later day is no change.
#[must_use]
pub fn digest(statement: &Value) -> String {
    let mut content = statement.clone();
    if let Some(map) = content.as_object_mut() {
        map.remove("valid_from");
        map.remove("client_reference");
    }
    let hash = Sha256::digest(content.to_string().as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn vat_id(v: &str) -> bool {
    let b = v.as_bytes();
    (4..=14).contains(&b.len())
        && b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'*' | b'.'))
}

fn iso(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

/// Send every holder statement whose content changed since konto acknowledged
/// it. Returns how many were sent.
///
/// # Errors
///
/// A database failure, or konto refusing or not answering; statements sent
/// before the failure stay recorded.
pub async fn reconcile(pool: &PgPool, tenant: &str, konto: &Upstream) -> anyhow::Result<usize> {
    let today = mako_fristen::heute();
    // Active supply components of customers not erased, with what the last
    // statements covered and when the customer last changed.
    let rows: Vec<Due> = sqlx::query_as(
        "SELECT ku.id AS customer, ku.updated_at, ku.kundentyp, ku.geschaeftspartner, ku.umsatzsteuer_id,
                k.id AS component, v.id AS vertrag, v.vertrags_nr
           FROM kunden ku
           JOIN versorgungsvertraege v ON v.tenant = ku.tenant AND v.customer_id = ku.id
           JOIN vertragskomponenten k ON k.tenant = v.tenant AND k.vertrag_id = v.id
          WHERE ku.tenant = $1 AND ku.erased_at IS NULL
            AND k.status = 'AKTIV' AND (k.lieferende IS NULL OR k.lieferende >= heute())
            AND (NOT EXISTS (SELECT 1 FROM konto_holder_statements s
                              WHERE s.tenant = ku.tenant AND s.customer_id = ku.id
                                AND k.id = ANY (s.components))
                 OR EXISTS (SELECT 1 FROM konto_holder_statements s
                             WHERE s.tenant = ku.tenant AND s.customer_id = ku.id
                               AND s.customer_seen <> ku.updated_at))
          ORDER BY ku.id, k.id",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await?;

    let mut holders: BTreeMap<Uuid, (Holder, time::OffsetDateTime, Vec<Covered>)> = BTreeMap::new();
    for Due {
        customer,
        updated_at,
        kundentyp,
        geschaeftspartner,
        umsatzsteuer_id,
        component,
        vertrag,
        vertrags_nr: nummer,
    } in rows
    {
        holders
            .entry(customer)
            .or_insert_with(|| {
                (
                    Holder {
                        customer,
                        kundentyp,
                        geschaeftspartner,
                        umsatzsteuer_id,
                    },
                    updated_at,
                    Vec::new(),
                )
            })
            .2
            .push((
                component,
                [
                    format!("mako:vertrag/{nummer}"),
                    format!("mako:vertrag/{vertrag}"),
                ],
            ));
    }

    let mut sent = 0;
    for (holder, seen, components) in holders.into_values() {
        // One statement per account, naming only the contracts konto binds to it.
        let mut accounts: BTreeMap<String, (BTreeSet<String>, Vec<Uuid>)> = BTreeMap::new();
        for (component, own_contract) in components {
            let name = component.to_string();
            let lookup: Option<super::SiteLookup> = konto
                .json(
                    konto
                        .get("/v1/sites")
                        .query(&[("engine", "mako"), ("component", name.as_str())]),
                )
                .await?;
            let Some(super::SiteLookup { site }) = lookup else {
                continue;
            };
            // A binding naming another customer's contract is konto's error,
            // and this customer's name must not reach that account.
            if !site.active
                || site.engine != "mako"
                || site.purpose != "supply"
                || site.component != name
                || !own_contract.contains(&site.contract)
            {
                continue;
            }
            let entry = accounts.entry(site.account).or_default();
            entry.0.insert(site.contract);
            entry.1.push(component);
        }
        for (account, (contracts, components)) in accounts {
            let mut doc = match statement(&holder, &contracts, today) {
                Ok(doc) => doc,
                Err(Unvollstaendig(fact)) => {
                    tracing::warn!(customer = %holder.customer, %account, fact, "holder statement lacks a required fact");
                    let outcome = Err(fact);
                    record(pool, tenant, &holder, seen, &account, &components, outcome).await?;
                    continue;
                }
            };
            let digest = digest(&doc);
            let last: Option<Option<String>> = sqlx::query_scalar(
                "SELECT digest FROM konto_holder_statements WHERE tenant=$1 AND customer_id=$2 AND account=$3",
            )
            .bind(tenant)
            .bind(holder.customer)
            .bind(&account)
            .fetch_optional(pool)
            .await?;
            if last.flatten().as_deref() != Some(digest.as_str()) {
                let reference = format!("holder-{}-{}", holder.customer, &digest[..16]);
                doc["client_reference"] = json!(reference);
                let path = format!("/v1/accounts/{}/holder", urlencoding(&account));
                let answer: Value = konto
                    .json(
                        konto
                            .post(&path)
                            .header("Idempotency-Key", &reference)
                            .json(&doc),
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("konto has no account {account}"))?;
                // konto keeps a statement for another holder id but bills the
                // holder stated first; only a person can resolve which is right.
                if answer["use"] == "other_holder" {
                    tracing::warn!(customer = %holder.customer, %account, "konto bills this account to another holder");
                }
                sent += 1;
            }
            let outcome = Ok(digest.as_str());
            record(pool, tenant, &holder, seen, &account, &components, outcome).await?;
        }
    }
    Ok(sent)
}

/// An active supply component of a customer whose statement may be due.
#[derive(sqlx::FromRow)]
struct Due {
    customer: Uuid,
    updated_at: time::OffsetDateTime,
    kundentyp: String,
    geschaeftspartner: Option<Value>,
    umsatzsteuer_id: Option<String>,
    component: Uuid,
    vertrag: Uuid,
    vertrags_nr: String,
}

/// A component and the two names its contract travels under at konto.
type Covered = (Uuid, [String; 2]);

/// Record what konto acknowledged (`Ok(digest)`) or why nothing was sent
/// (`Err(fact)`), with the customer row it was built from.
async fn record(
    pool: &PgPool,
    tenant: &str,
    holder: &Holder,
    seen: time::OffsetDateTime,
    account: &str,
    components: &[Uuid],
    outcome: Result<&str, &str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO konto_holder_statements
                (tenant, customer_id, account, components, customer_seen, digest, refusal)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (tenant, customer_id, account) DO UPDATE
            SET components = EXCLUDED.components, customer_seen = EXCLUDED.customer_seen,
                digest = EXCLUDED.digest, refusal = EXCLUDED.refusal, sent_at = clock_timestamp()",
    )
    .bind(tenant)
    .bind(holder.customer)
    .bind(account)
    .bind(components)
    .bind(seen)
    .bind(outcome.ok())
    .bind(outcome.err())
    .execute(pool)
    .await
    .map(drop)
}

fn urlencoding(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn erika(gp: Value) -> Holder {
        Holder {
            customer: Uuid::nil(),
            kundentyp: "B2C".into(),
            geschaeftspartner: Some(gp),
            umsatzsteuer_id: None,
        }
    }

    fn contracts() -> BTreeSet<String> {
        BTreeSet::from(["mako:vertrag/00000077".to_owned()])
    }

    #[test]
    fn a_household_is_an_individual_by_post() {
        let doc = statement(
            &erika(json!({"_typ":"GESCHAEFTSPARTNER","vorname":"Erika","nachname":"Mustermann",
                "adresse":{"strasse":"Lindenstraße","hausnummer":"12","postleitzahl":"80331","ort":"München","landescode":"DE"},
                "kontaktwege":[{"kontaktart":"E_MAIL","kontaktwert":"erika@example.org","istBevorzugterKontaktweg":true}]})),
            &contracts(),
            time::macros::date!(2027 - 01 - 01),
        )
        .unwrap();
        assert_eq!(
            doc["party"],
            json!({"kind":"individual","given_name":"Erika","family_name":"Mustermann"})
        );
        assert_eq!(doc["postal_address"]["house_number"], "12");
        assert_eq!(doc["delivery"], json!({"channel":"post"}));
        assert_eq!(doc["contact"]["email"], "erika@example.org");
        assert_eq!(doc["valid_from"], "2027-01-01");
        assert_eq!(doc["contracts"], json!(["mako:vertrag/00000077"]));
    }

    #[test]
    fn a_business_is_an_organization_with_its_vat_id() {
        let mut holder = erika(
            json!({"_typ":"GESCHAEFTSPARTNER","organisationsname":"Bäckerei Muster GmbH",
            "adresse":{"strasse":"Markt","postleitzahl":"50667","ort":"Köln"}}),
        );
        holder.kundentyp = "B2B_SLP".into();
        holder.umsatzsteuer_id = Some("DE123456789".into());
        let doc = statement(&holder, &contracts(), time::macros::date!(2027 - 01 - 01)).unwrap();
        assert_eq!(
            doc["party"],
            json!({"kind":"organization","name":"Bäckerei Muster GmbH","vat_id":"DE123456789"})
        );
        assert_eq!(doc["postal_address"]["country"], "DE");
    }

    #[test]
    fn a_missing_fact_is_named_not_guessed() {
        let no_street = erika(json!({"_typ":"GESCHAEFTSPARTNER","nachname":"Mustermann",
            "adresse":{"postleitzahl":"50667","ort":"Köln"}}));
        assert_eq!(
            statement(
                &no_street,
                &contracts(),
                time::macros::date!(2027 - 01 - 01)
            ),
            Err(Unvollstaendig("adresse.strasse"))
        );
        let no_name = erika(json!({"_typ":"GESCHAEFTSPARTNER","vorname":"Erika",
            "adresse":{"strasse":"Markt","postleitzahl":"50667","ort":"Köln"}}));
        assert_eq!(
            statement(&no_name, &contracts(), time::macros::date!(2027 - 01 - 01)),
            Err(Unvollstaendig("nachname"))
        );
    }

    #[test]
    fn the_day_alone_is_no_change() {
        let holder = erika(json!({"_typ":"GESCHAEFTSPARTNER","nachname":"Mustermann",
            "adresse":{"strasse":"Markt","postleitzahl":"50667","ort":"Köln"}}));
        let a = statement(&holder, &contracts(), time::macros::date!(2027 - 01 - 01)).unwrap();
        let b = statement(&holder, &contracts(), time::macros::date!(2027 - 02 - 01)).unwrap();
        assert_eq!(digest(&a), digest(&b));
        let mut moved = holder.clone();
        moved.geschaeftspartner.as_mut().unwrap()["adresse"]["ort"] = json!("Bonn");
        let c = statement(&moved, &contracts(), time::macros::date!(2027 - 02 - 01)).unwrap();
        assert_ne!(digest(&a), digest(&c));
    }
}
