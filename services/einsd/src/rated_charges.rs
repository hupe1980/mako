//! Immutable rated-charge lines for a plant's settled month.

use anyhow::{Context, Result};
use eeg_billing::ust::{KLEINUNTERNEHMER_BT120, VatStatus};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};

use crate::pg::{AnlageRow, SettleResult};
use crate::pg_einspeiser::Einspeiser;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Treatment {
    operator: String,
    supply_point: String,
    product: String,
    // A genuine market premium is outside the scope of VAT (UStAE 2.5(18), p. 55).
    vat: Option<VatStatus>,
}

#[derive(Serialize, Deserialize)]
struct Basis {
    treatment: Treatment,
    /// The signed, cumulative charge in the current treatment.
    net: Decimal,
    /// The original line in this treatment, cited by every adjustment to it.
    reference: String,
}

/// Record the difference to the previous decided receipt, under the receipt chain's transaction lock.
pub(crate) async fn record(
    conn: &mut PgConnection,
    tenant: &str,
    plant: &AnlageRow,
    operator: &Einspeiser,
    receipt: &SettleResult,
    entitlement: Decimal,
) -> Result<()> {
    let previous: Option<(Json<Basis>, String)> = sqlx::query_as(
        "SELECT basis, documents->0->>'source_reference' FROM feed_in_ratings
         WHERE tenant = $1 AND tr_id = $2 AND billing_year = $3 AND billing_month = $4
         ORDER BY receipt_sequence DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(&receipt.tr_id)
    .bind(receipt.billing_year)
    .bind(receipt.billing_month)
    .fetch_optional(&mut *conn)
    .await?;
    // A correction addresses the issued line, even after a registration change.
    let (previous, source_reference) = match &previous {
        Some((basis, source)) => (Some(&basis.0), source.as_str()),
        None => (
            None,
            plant.feed_in_contract.as_deref().unwrap_or(&plant.tr_id),
        ),
    };
    let treatment = Treatment {
        operator: operator.einspeiser_id.clone(),
        supply_point: plant.malo_id.clone(),
        product: receipt.settlement_model.clone(),
        vat: if crate::models::ist_marktpraemie(&receipt.settlement_model) || entitlement.is_zero()
        {
            None
        } else {
            Some(operator.vat_status().map_err(anyhow::Error::msg)?)
        },
    };
    let net = -entitlement.normalize();
    if previous.is_some_and(|p| {
        p.treatment.operator != treatment.operator
            || p.treatment.supply_point != treatment.supply_point
    }) {
        return Err(crate::settle::Verweigert(format!(
            "Plant {} has a different payee or supply point on its recorded settlement for {:04}-{:02}",
            receipt.tr_id, receipt.billing_year, receipt.billing_month)).into());
    }
    if previous.map_or(net.is_zero(), |p| {
        p.net == net && (net.is_zero() || p.treatment == treatment)
    }) {
        return Ok(());
    }

    // Hash the stored rating evidence and its payee/tax declaration. Bank details stay private.
    let digest: String = sqlx::query_scalar(
        "SELECT 'sha256:' || encode(sha256(convert_to(jsonb_build_array(
                'einsd.rating.v1', tenant, tr_id, billing_year, billing_month, settlement_model,
                einspeisemenge_kwh, settlement_eur, status, positions_json, $3::jsonb, $4::text)::text,
                'UTF8')), 'hex')
         FROM settlement_receipts WHERE tenant = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(receipt.id)
    .bind(Json(&treatment))
    .bind(source_reference)
    .fetch_one(&mut *conn)
    .await?;
    let (from, until) =
        crate::handlers::billing_month_range(receipt.billing_year, receipt.billing_month)
            .context("invalid rated service period")?;
    let to = mako_fristen::berlin_date(until)
        .previous_day()
        .context("missing last service day")?;
    let period = json!({"from":mako_fristen::berlin_date(from).to_string(),"to":to.to_string(),"zone":"Europe/Berlin"});
    let reference = |index: usize| format!("einsd:{}:{}:{index}", receipt.id, receipt.ketten_folge);
    let mut lines = Vec::with_capacity(2);
    let mut anchor = reference(0);
    if let Some(old) = previous.filter(|p| !p.net.is_zero()) {
        if old.treatment == treatment {
            let delta = billing::exact::sub(net, old.net)?;
            lines.push(line(
                &old.treatment,
                source_reference,
                delta,
                &anchor,
                Some(&old.reference),
                &period,
                &digest,
            ));
            anchor.clone_from(&old.reference);
        } else {
            lines.push(line(
                &old.treatment,
                source_reference,
                -old.net,
                &anchor,
                Some(&old.reference),
                &period,
                &digest,
            ));
            anchor = reference(1);
        }
    }
    if !net.is_zero() && previous.is_none_or(|old| old.net.is_zero() || old.treatment != treatment)
    {
        lines.push(line(
            &treatment,
            source_reference,
            net,
            &anchor,
            None,
            &period,
            &digest,
        ));
    }
    let basis = Basis {
        treatment,
        net,
        reference: anchor,
    };
    sqlx::query("INSERT INTO feed_in_ratings
                  (tenant, tr_id, billing_year, billing_month, receipt_id, receipt_sequence, basis, documents)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(tenant).bind(&receipt.tr_id).bind(receipt.billing_year).bind(receipt.billing_month)
        .bind(receipt.id).bind(receipt.ketten_folge).bind(Json(basis)).bind(Json(lines))
        .execute(conn).await?;
    Ok(())
}

fn line(
    treatment: &Treatment,
    source_reference: &str,
    amount: Decimal,
    reference: &str,
    corrects: Option<&str>,
    period: &Value,
    digest: &str,
) -> Value {
    let amount = amount.normalize();
    let mut doc = json!({
        "profile":"rated-charge@1", "client_reference":reference,
        "source_reference":source_reference, "product":treatment.product, "section":"feed-in",
        "service_period":period, "net_amount":{"currency":"EUR","value":amount.to_string(),"scale":amount.scale()},
        "description":"Einspeiseabrechnung", "rating_evidence_digest":digest
    });
    if let Some(vat) = treatment.vat {
        doc["tax_category"] = json!(if vat.is_exempt() { "E" } else { "S" });
        doc["tax_rate"] = json!(vat.ust_rate().to_string());
        if vat.is_exempt() {
            doc["tax_exemption"] = json!({"text":KLEINUNTERNEHMER_BT120});
        }
    } else {
        doc["tax_category"] = json!("O");
        doc["tax_exemption"] = json!({"code":"VATEX-EU-O","text":"Nicht steuerbarer Zuschuss (UStAE Abschnitt 2.5 Absatz 18)."});
    }
    if let Some(original) = corrects {
        doc["corrects"] = json!(original);
    }
    doc
}
