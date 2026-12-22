//! Creditor-scoped intake of konto suspension orders.

pub mod holder;
pub mod reconciliation;

use std::{collections::BTreeSet, time::Duration};

use anyhow::{Context as _, ensure};
use mako_service::{Befund, CloudEvent, EventPayload, http::Upstream};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use secrecy::ExposeSecret as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::KontoConfig;

fn secure_url(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

pub(crate) fn evidence_token(cfg: &crate::config::VertragdConfig) -> Option<&str> {
    let konto = cfg.konto.as_ref()?;
    let token = cfg.accountingd_api_key.as_deref()?.trim();
    (secure_url(&cfg.accountingd_url)
        && !token.is_empty()
        && token != konto.token.expose_secret().trim()
        && token != konto.billingd_token.expose_secret().trim())
    .then_some(token)
}

impl KontoConfig {
    pub(crate) fn befunde(&self) -> Vec<Befund> {
        let mut findings = Vec::new();
        for (path, value) in [
            ("konto.url", &self.url),
            ("konto.billingd_url", &self.billingd_url),
        ] {
            if !secure_url(value) {
                findings.push(Befund::blockiert(
                    path,
                    "Set an HTTPS base URL without credentials.",
                ));
            }
        }
        if self.token.expose_secret().trim().is_empty() {
            findings.push(Befund::blockiert(
                "konto.token",
                "Set the creditor-scoped mako producer credential.",
            ));
        }
        if self.billingd_token.expose_secret().trim().is_empty()
            || self.billingd_token.expose_secret() == self.token.expose_secret()
        {
            findings.push(Befund::blockiert(
                "konto.billingd_token",
                "Use a separate billingd credential with read-billing permission.",
            ));
        }
        findings
    }
}

pub(crate) fn spawn(
    pool: &PgPool,
    tenant: &str,
    config: &KontoConfig,
    http: reqwest::Client,
    shutdown: CancellationToken,
) {
    let billing = Upstream::new(
        "billingd",
        &config.billingd_url,
        Some(config.billingd_token.clone()),
        http.clone(),
    );
    let up = Upstream::new("kontod", &config.url, Some(config.token.clone()), http);
    let pool = pool.clone();
    let tenant = tenant.to_owned();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                result = pull(&pool, &tenant, &up, &billing) => if let Err(error) = result {
                    tracing::warn!(%error, "konto order pull awaits retry");
                },
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                result = holder::reconcile(&pool, &tenant, &up) => match result {
                    Ok(0) => {}
                    Ok(sent) => tracing::info!(sent, "account holder statements sent to konto"),
                    Err(error) => tracing::warn!(%error, "account holder statements await retry"),
                },
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(60)) => {},
            }
        }
    });
}

#[derive(Deserialize)]
struct Page {
    orders: Vec<Value>,
}

// An additive order@1 field keeps the same profile version.
#[derive(Deserialize)]
struct Request {
    profile: String,
    client_reference: String,
    creditor: String,
    account: String,
    items: Vec<Item>,
    #[serde(default, rename = "extensions")]
    _extensions: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    action: Action,
    product: Product,
    site: Option<Site>,
    lifts: Option<LiftTarget>,
    suspension: Option<Suspension>,
    #[serde(default, rename = "extensions")]
    _extensions: Option<serde_json::Map<String, Value>>,
}

#[derive(Clone, Copy, Deserialize, Serialize, sqlx::Type, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
enum Action {
    Suspend,
    Resume,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Product {
    id: String,
}

#[derive(Deserialize)]
struct LiftTarget {
    client_reference: String,
    item: String,
}

#[derive(Deserialize)]
struct Site {
    component: String,
    contract: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Suspension {
    earliest: Day,
    reviewer: String,
    #[schemars(extend("format" = "date"))]
    decided_on: String,
    #[schemars(extend("pattern" = "^sha256:[0-9a-f]{64}$"))]
    evidence_digest: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Day {
    #[schemars(extend("format" = "date"))]
    date: String,
    #[schemars(extend("const" = "Europe/Berlin"))]
    zone: String,
}

#[derive(Deserialize)]
struct Binding {
    #[serde(default)]
    extensions: Value,
    id: String,
    purpose: String,
    engine: String,
    account: String,
    product: String,
    component: String,
    contract: String,
    active: bool,
}

#[derive(Deserialize)]
struct SiteLookup {
    site: Binding,
}

#[derive(Deserialize)]
struct ReviewedClaims {
    client_reference: String,
    account: String,
    contract: String,
    evidence: String,
    decided_on: String,
    trace: String,
    total: usize,
    claims: Vec<ReviewedClaim>,
}

#[derive(Deserialize)]
struct ReviewedClaim {
    claim: String,
    bill: Option<String>,
    due: Option<String>,
    open: Option<String>,
    posting: u16,
    trace: String,
    withheld: usize,
    charges: Vec<Charge>,
}

#[derive(Deserialize, Serialize)]
struct Charge {
    charge: String,
    evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    corrects: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
}

impl Charge {
    fn valid(&self) -> bool {
        id(&self.charge, 128)
            && digest_valid(&self.evidence)
            && match (&self.corrects, self.kind.as_deref()) {
                (None, None) => true,
                (Some(original), Some("difference" | "reversal" | "rerating")) => {
                    id(original, 128) && original != &self.charge
                }
                _ => false,
            }
    }
}

impl ReviewedClaim {
    // konto-ledger Books::items identifies a receivable by its bill and
    // doubleentry posting index. A contract reference identifies many bills.
    fn verified_bill(&self) -> Option<&str> {
        let bill = self.bill.as_deref()?;
        let (reference, index) = self.claim.split_once('#')?;

        if reference != bill
            || bill.trim() != bill
            || bill.is_empty()
            || bill.chars().any(char::is_control)
            || self.posting.to_string() != index
        {
            return None;
        }
        let _due = time::Date::parse(
            self.due.as_deref()?,
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .ok()?;
        // A reviewed contract can include credits. Retain the sign, reject
        // a cleared item and never round a fractional cent into a match.
        let raw = self.open.as_deref()?;
        let unsigned = raw.strip_prefix('-').unwrap_or(raw);
        if !unsigned.starts_with(|c: char| c.is_ascii_digit())
            || unsigned.ends_with('.')
            || !unsigned.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        {
            return None;
        }
        let cents = Decimal::from_str_exact(raw)
            .ok()?
            .checked_mul(Decimal::ONE_HUNDRED)?;
        (!cents.is_zero() && cents.fract().is_zero() && i64::try_from(cents).is_ok())
            .then_some(bill)
    }
}

impl ReviewedClaims {
    fn covers(&self, order: &Request, site: &Binding, decision: &Suspension) -> bool {
        // konto-ledger bill_items aggregates each contract into one posting per bill.
        let mut bills = BTreeSet::new();
        let mut charges = BTreeSet::new();
        self.client_reference == order.client_reference
            && self.account == order.account
            && self.contract == site.contract
            && self.evidence == decision.evidence_digest
            && self.decided_on == decision.decided_on
            && self.trace == "traced"
            && self.total == self.claims.len()
            && !self.claims.is_empty()
            && self.claims.iter().all(|c| {
                c.trace == "traced"
                    && c.withheld == 0
                    && !c.charges.is_empty()
                    && c.verified_bill().is_some_and(|bill| bills.insert(bill))
                    && c.charges
                        .iter()
                        .all(|proof| proof.valid() && charges.insert(&proof.charge))
            })
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    #[schemars(extend("const" = "order@1"))]
    profile: &'static str,
    client_reference: String,
    state: OrderState,
    items: Vec<OutcomeItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    extensions: Extensions,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Extensions {
    #[serde(rename = "de.mako")]
    detail: Findings,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Findings {
    findings: Vec<Finding>,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Finding {
    item: String,
    code: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum OrderState {
    Held,
    Rejected,
    Completed,
    Cancelled,
    Failed,
    Partial,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
enum ItemState {
    Failed,
    Held,
    Rejected,
    Completed,
    Cancelled,
}

#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OutcomeItem {
    id: String,
    product: Product,
    action: Action,
    state: ItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    suspension: Option<Suspension>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Reason {
    code: ReasonCode,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
enum ReasonCode {
    #[serde(rename = "order.invalid")]
    Invalid,
    #[serde(rename = "suspension.unknown-product")]
    UnknownProduct,
    #[serde(rename = "suspension.not-active")]
    Inactive,
    #[serde(rename = "other")]
    Other,
}

impl EventPayload for Outcome {
    const TYPE: &'static str = mako_events::vertrag::SUSPENSION_ORDER_CHANGED;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:order:1");
}

fn id(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn digest_valid(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

impl Suspension {
    fn valid(&self) -> bool {
        let date = |s: &str| {
            time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).ok()
        };
        self.earliest.zone == "Europe/Berlin"
            && id(&self.reviewer, 128)
            && date(&self.earliest.date).is_some()
            && date(&self.decided_on).is_some_and(|d| d <= mako_fristen::heute())
            && digest_valid(&self.evidence_digest)
    }
}

/// Pull the producer's orders. One malformed order cannot skip later siblings on the page.
pub async fn pull(
    pool: &PgPool,
    tenant: &str,
    up: &Upstream,
    billing: &Upstream,
) -> anyhow::Result<()> {
    let orders: Page = up
        .json(up.get("/v1/orders").query(&[("engine", "mako")]))
        .await?
        .context("kontod order endpoint missing")?;
    let mut errors = 0;
    for document in orders.orders {
        if let Err(error) = receive(pool, tenant, up, billing, document).await {
            tracing::warn!(%error, "konto order not admitted");
            errors += 1;
        }
    }
    ensure!(errors == 0, "{errors} konto orders await intake");
    Ok(())
}

async fn receive(
    pool: &PgPool,
    tenant: &str,
    up: &Upstream,
    billing: &Upstream,
    document: Value,
) -> anyhow::Result<()> {
    let digest = crate::bestellung::sha256_hex(&serde_jcs::to_vec(&document)?);
    let request: Request = serde_json::from_value(document)?;
    ensure!(
        request.profile == "order@1" && request.creditor == tenant,
        "unexpected profile or creditor"
    );
    ensure!(
        id(&request.account, 128)
            && id(&request.client_reference, 128)
            && request.client_reference.trim() == request.client_reference
            && request
                .client_reference
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b))
            && !request.items.is_empty(),
        "missing order identity"
    );
    let mut ids = BTreeSet::new();
    ensure!(
        request
            .items
            .iter()
            .all(|item| id(&item.id, 64) && id(&item.product.id, 128) && ids.insert(&item.id)),
        "invalid or repeated order item identity"
    );
    if let Some(known) = sqlx::query_scalar::<_, String>(
        "SELECT digest FROM konto_orders WHERE tenant=$1 AND reference=$2",
    )
    .bind(tenant)
    .bind(&request.client_reference)
    .fetch_optional(pool)
    .await?
    {
        ensure!(
            known == digest,
            "order reference reused with changed content"
        );
        return Ok(());
    }

    let reviewed = if request.items.iter().any(|i| i.action == Action::Suspend) {
        // A transport failure needs a retry. A successful response with
        // malformed evidence must yield an explicit hold for this order.
        up.json::<Value>(
            up.get("/v1/orders/claims")
                .query(&[("client_reference", &request.client_reference)]),
        )
        .await?
        .and_then(|value| serde_json::from_value::<ReviewedClaims>(value).ok())
    } else {
        None
    };
    let mut decisions = Vec::with_capacity(request.items.len());
    for item in &request.items {
        decisions.push(match item.action {
            Action::Suspend => {
                Some(verify_suspend(pool, up, billing, &request, item, reviewed.as_ref()).await?)
            }
            Action::Resume => None,
        });
    }

    let mut tx = pool.begin().await?;
    // Serialize a lift and a suspension of the same account, including first admission.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("konto-order/{tenant}/{}", request.account))
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query("INSERT INTO konto_orders (tenant,reference,account,digest) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(&request.client_reference).bind(&request.account).bind(&digest).execute(&mut *tx).await?.rows_affected();
    if inserted == 0 {
        let existing: String =
            sqlx::query_scalar("SELECT digest FROM konto_orders WHERE tenant=$1 AND reference=$2")
                .bind(tenant)
                .bind(&request.client_reference)
                .fetch_one(&mut *tx)
                .await?;
        ensure!(
            existing == digest,
            "order reference reused with changed content"
        );
        return Ok(());
    }

    let mut changed = BTreeSet::from([request.client_reference.clone()]);
    for (item, decision) in request.items.iter().zip(decisions) {
        let result = match decision {
            Some(verified) => verified,
            None => lift(&mut tx, &request, item, &mut changed).await?,
        };
        let b = result.binding.as_ref();
        let original = result.original.as_ref();
        let evidence = item
            .suspension
            .as_ref()
            .filter(|s| b.is_some() && item.action == Action::Suspend && s.valid())
            .map(serde_json::to_value)
            .transpose()?;
        sqlx::query("INSERT INTO konto_order_items (tenant,reference,item_id,action,product,component,contract,binding_id,malo_id,legal_evidence,state,reason,original_reference,original_item_id)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(tenant).bind(&request.client_reference).bind(&item.id).bind(item.action).bind(&item.product.id)
            .bind(b.map(|b| &b.component)).bind(b.map(|b| &b.contract)).bind(b.and_then(|b| b.binding_id.as_deref())).bind(b.map(|b| &b.malo))
            .bind(evidence).bind(result.state).bind(result.reason)
            .bind(original.map(|o| &o.0)).bind(original.map(|o| &o.1))
            .execute(&mut *tx).await?;
    }
    for reference in changed {
        publish(&mut tx, tenant, &reference).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct OrderSite {
    binding_id: Option<String>,
    component: String,
    contract: String,
    malo: String,
}

struct Decision {
    state: &'static str,
    reason: Option<&'static str>,
    binding: Option<OrderSite>,
    original: Option<(String, String)>,
}
impl Decision {
    fn reject(reason: &'static str) -> Self {
        Self {
            state: "rejected",
            reason: Some(reason),
            binding: None,
            original: None,
        }
    }
    fn hold(reason: &'static str, binding: Option<OrderSite>) -> Self {
        Self {
            state: "held",
            reason: Some(reason),
            binding,
            original: None,
        }
    }
}

async fn verify_suspend(
    pool: &PgPool,
    up: &Upstream,
    billing: &Upstream,
    request: &Request,
    item: &Item,
    reviewed: Option<&ReviewedClaims>,
) -> anyhow::Result<Decision> {
    let Some(suspension) = item
        .suspension
        .as_ref()
        .filter(|s| s.valid() && item.lifts.is_none())
    else {
        return Ok(Decision::reject("order.invalid"));
    };
    let Ok(product) = Uuid::parse_str(&item.product.id) else {
        return Ok(Decision::reject("suspension.unknown-product"));
    };
    let components: Vec<(Uuid,Option<String>,String,bool)> = sqlx::query_as(
        "SELECT k.id,k.malo_id,v.vertrags_nr,(k.status='AKTIV' AND k.sparte IN ('STROM','GAS') AND k.lieferbeginn <= heute() AND (k.lieferende IS NULL OR k.lieferende >= heute()))
         FROM vertragskomponenten k JOIN versorgungsvertraege v ON v.id=k.vertrag_id AND v.tenant=k.tenant
         WHERE k.tenant=$1 AND v.id=$2")
        .bind(&request.creditor).bind(product).fetch_all(pool).await?;
    if components.is_empty() {
        return Ok(Decision::reject("suspension.unknown-product"));
    }
    let component = match &item.site {
        Some(site) => components
            .iter()
            .find(|(id, ..)| id.to_string() == site.component),
        None if components.len() == 1 => components.first(),
        None => return Ok(Decision::hold("site_required", None)),
    };
    let Some((component_id, Some(malo), number, true)) = component else {
        return Ok(Decision::reject("suspension.not-active"));
    };
    if malo.parse::<rubo4e::identifiers::MaloId>().is_err() {
        return Ok(Decision::reject("order.invalid"));
    }
    let contract_number = format!("mako:vertrag/{number}");
    let contract_id = format!("mako:vertrag/{product}");
    let requested_contract = item.site.as_ref().and_then(|site| site.contract.as_deref());
    if requested_contract.is_some_and(|c| c != contract_number && c != contract_id) {
        return Ok(Decision::reject("order.invalid"));
    }
    let name = component_id.to_string();
    let lookup: Option<SiteLookup> = up
        .json(
            up.get("/v1/sites")
                .query(&[("engine", "mako"), ("component", &name)]),
        )
        .await?;
    let Some(SiteLookup { site: b }) = lookup else {
        return Ok(Decision::hold(
            "binding_missing",
            Some(OrderSite {
                binding_id: None,
                component: name,
                contract: requested_contract.unwrap_or(&contract_number).to_owned(),
                malo: malo.clone(),
            }),
        ));
    };
    if !b.active
        || b.purpose != "supply"
        || b.engine != "mako"
        || b.component != name
        || b.product != item.product.id
        || b.account != request.account
        || b.extensions
            .pointer("/energy/marktlokation")
            .and_then(Value::as_str)
            != Some(malo.as_str())
        || !id(&b.id, 128)
        || !(b.contract == contract_number || b.contract == contract_id)
        || item
            .site
            .as_ref()
            .and_then(|s| s.contract.as_deref())
            .is_some_and(|c| c != b.contract)
    {
        return Ok(Decision::reject("order.invalid"));
    }
    let reason =
        if let Some(snapshot) = reviewed.filter(|claims| claims.covers(request, &b, suspension)) {
            let charges: Vec<_> = snapshot
                .claims
                .iter()
                .flat_map(|claim| &claim.charges)
                .collect();
            #[derive(Serialize)]
            struct ChargeMatch<'a> {
                tenant: &'a str,
                contract: &'a str,
                malo_id: &'a str,
                charges: Vec<&'a Charge>,
            }
            let body = serde_json::to_vec(&ChargeMatch {
                tenant: &request.creditor,
                contract: &b.contract,
                malo_id: malo,
                charges,
            })?;
            // Never split evidence across database snapshots or retry an oversized body.
            let matched = body.len() <= 8 * 1024 * 1024
                && billing
                    .json::<bool>(
                        billing
                            .post("/api/v1/billing/charges/match")
                            .header(reqwest::header::CONTENT_TYPE, "application/json")
                            .body(body),
                    )
                    .await?
                    .context("billingd charge matching endpoint missing")?;
            if matched {
                "commissioning_required"
            } else {
                "local_claim_match_required"
            }
        } else {
            "case_ownership_unverified"
        };
    Ok(Decision::hold(
        reason,
        Some(OrderSite {
            binding_id: Some(b.id),
            component: name,
            contract: b.contract,
            malo: malo.clone(),
        }),
    ))
}

#[derive(sqlx::FromRow)]
struct PriorSuspension {
    reference: String,
    item_id: String,
    sector_case: Option<Uuid>,
    lift_complete: bool,
    #[sqlx(flatten)]
    site: OrderSite,
}

async fn lift(
    conn: &mut PgConnection,
    request: &Request,
    item: &Item,
    changed: &mut BTreeSet<String>,
) -> anyhow::Result<Decision> {
    if item.suspension.is_some() {
        return Ok(Decision::reject("order.invalid"));
    }
    let Some(target) = &item.lifts else {
        return Ok(Decision::hold("original_suspension_unverified", None));
    };
    if !id(&target.client_reference, 128) || !id(&target.item, 64) {
        return Ok(Decision::reject("order.invalid"));
    }
    let original: Option<PriorSuspension> = sqlx::query_as(
        "SELECT i.reference,i.item_id,i.sector_case,(i.restored_at IS NOT NULL OR i.state IN ('failed','cancelled','rejected')) AS lift_complete,i.binding_id,i.component,i.contract,i.malo_id AS malo
        FROM konto_order_items i JOIN konto_orders o USING(tenant,reference)
        WHERE i.tenant=$1 AND o.account=$2 AND i.action='suspend' AND i.product=$3
          AND i.reference=$4 AND i.item_id=$5 AND i.component IS NOT NULL AND i.contract IS NOT NULL AND i.malo_id IS NOT NULL
          AND ($6::text IS NULL OR i.component=$6) FOR UPDATE OF i")
        .bind(&request.creditor).bind(&request.account).bind(&item.product.id)
        .bind(&target.client_reference).bind(&target.item)
        .bind(item.site.as_ref().map(|s|&s.component))
        .fetch_optional(&mut *conn).await?;
    let Some(original) = original else {
        return Ok(Decision::hold("original_suspension_unverified", None));
    };
    if let Some(requested) = item.site.as_ref().and_then(|site| site.contract.as_deref())
        && requested != original.site.contract
        && requested != format!("mako:vertrag/{}", item.product.id)
    {
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM versorgungsvertraege WHERE tenant=$1 AND id=$2 AND 'mako:vertrag/' || vertrags_nr = $3)",
        )
        .bind(&request.creditor)
        .bind(Uuid::parse_str(&item.product.id)?)
        .bind(requested)
        .fetch_one(&mut *conn).await?;
        if !matches {
            return Ok(Decision::reject("order.invalid"));
        }
    }
    if item.site.is_none() {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM vertragskomponenten WHERE tenant=$1 AND vertrag_id=$2",
        )
        .bind(&request.creditor)
        .bind(Uuid::parse_str(&item.product.id)?)
        .fetch_one(&mut *conn)
        .await?;
        if count != 1 {
            return Ok(Decision::hold("site_required", None));
        }
    }
    if original.sector_case.is_some() {
        return Ok(Decision {
            state: if original.lift_complete {
                "completed"
            } else {
                "held"
            },
            reason: (!original.lift_complete).then_some("physical_outcome_required"),
            original: Some((original.reference, original.item_id)),
            binding: Some(original.site),
        });
    }
    // Only the never-commissioned hold can be withdrawn locally; no physical outcome is asserted.
    let withdrawn=sqlx::query("UPDATE konto_order_items SET state='cancelled',reason='creditor_withdrawal'
        WHERE tenant=$1 AND reference=$2 AND item_id=$3 AND state='held' AND reason IN ('case_ownership_unverified','binding_missing','local_claim_match_required','commissioning_required')")
        .bind(&request.creditor).bind(&original.reference).bind(&original.item_id).execute(&mut *conn).await?.rows_affected();
    if withdrawn == 1 {
        changed.insert(original.reference.clone());
    } else {
        let already:bool=sqlx::query_scalar("SELECT state='cancelled' AND reason='creditor_withdrawal' FROM konto_order_items WHERE tenant=$1 AND reference=$2 AND item_id=$3")
            .bind(&request.creditor).bind(&original.reference).bind(&original.item_id).fetch_one(&mut *conn).await?;
        if !already {
            return Ok(Decision::hold("physical_outcome_required", None));
        }
    }
    Ok(Decision {
        state: "completed",
        reason: None,
        original: Some((original.reference, original.item_id)),
        binding: Some(original.site),
    })
}

#[derive(sqlx::FromRow)]
struct ItemOutcomeRow {
    item_id: String,
    action: Action,
    product: String,
    state: ItemState,
    reason: Option<String>,
    legal_evidence: Option<sqlx::types::Json<Suspension>>,
}

async fn publish(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    reference: &str,
) -> anyhow::Result<()> {
    let rows: Vec<ItemOutcomeRow> = sqlx::query_as(
        "SELECT item_id,action,product,state,reason,legal_evidence FROM konto_order_items WHERE tenant=$1 AND reference=$2 ORDER BY item_id")
        .bind(tenant).bind(reference).fetch_all(&mut **tx).await?;
    let mut items = Vec::with_capacity(rows.len());
    let mut findings = Vec::new();
    for ItemOutcomeRow {
        item_id: id,
        action,
        product,
        state,
        reason,
        legal_evidence,
    } in rows
    {
        let code = reason.as_deref().map(|s| match s {
            "order.invalid" => ReasonCode::Invalid,
            "suspension.unknown-product" => ReasonCode::UnknownProduct,
            "suspension.not-active" => ReasonCode::Inactive,
            _ => ReasonCode::Other,
        });
        if let Some(code) = reason {
            findings.push(Finding {
                item: id.clone(),
                code,
            });
        }
        items.push(OutcomeItem {
            id,
            action,
            product: Product { id: product },
            state,
            suspension: legal_evidence.map(|json| json.0),
            reason: code.map(|code| Reason { code }),
        });
    }
    let first = items.first().context("order has no persisted items")?;
    let state = if items.iter().all(|i| i.state == first.state) {
        match first.state {
            ItemState::Failed => OrderState::Failed,
            ItemState::Held => OrderState::Held,
            ItemState::Completed => OrderState::Completed,
            ItemState::Cancelled => OrderState::Cancelled,
            ItemState::Rejected => OrderState::Rejected,
        }
    } else if items.iter().any(|i| i.state == ItemState::Held) {
        OrderState::Held
    } else if items.iter().any(|i| i.state == ItemState::Completed) {
        OrderState::Partial
    } else {
        OrderState::Failed
    };
    let reason = if state == OrderState::Completed {
        None
    } else {
        let reason = items
            .iter()
            .filter(|i| state != OrderState::Held || i.state == ItemState::Held)
            .find_map(|i| i.reason)
            .unwrap_or(Reason {
                code: ReasonCode::Other,
            });
        Some(reason)
    };
    let outcome = Outcome {
        profile: "order@1",
        client_reference: reference.into(),
        state,
        items,
        reason,
        extensions: Extensions {
            detail: Findings { findings },
        },
    };
    let event = CloudEvent::typed(
        mako_service::source("vertragd", tenant),
        reference,
        &outcome,
    )?
    .extension("tenantid", tenant)
    .extension("correlationid", reference)
    .with_partition_key(reference);
    mako_service::outbox::enqueue(tx, &event).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ReviewedClaim;

    #[test]
    fn posting_identity_and_cent_amount_are_exact() {
        let mut claim = ReviewedClaim {
            claim: "R-1#0".into(),
            bill: Some("R-1".into()),
            due: Some("2028-02-29".into()),
            open: None,
            posting: 0,
            trace: "traced".into(),
            withheld: 0,
            charges: Vec::new(),
        };
        for amount in ["0.01", "-1.50", "1.200", "92233720368547758.07"] {
            claim.open = Some(amount.into());
            assert_eq!(claim.verified_bill(), Some("R-1"), "{amount}");
        }
        for amount in ["1.001", "-0.00", "1e2", "1_00", "92233720368547758.08"] {
            claim.open = Some(amount.into());
            assert_eq!(claim.verified_bill(), None, "{amount}");
        }
        claim.open = Some("1.00".into());
        for key in ["R-2#0", "R-1", "R-1#00", "R-1#+1", "R-1#65536", "R-1#1#0"] {
            claim.claim = key.into();
            assert_eq!(claim.verified_bill(), None, "{key}");
        }
    }
}
