//! Wire representation of the unrounded lines used for invoice settlement.

use crate::error::{BillingError, BillingResult};
use billing::ExactDecimal;
use energy_billing::{RatedCharge, VatCategory};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn difference(new: Decimal, previous: Decimal) -> BillingResult<ExactDecimal> {
    ExactDecimal::new(new)
        .checked_sub(previous.into())
        .map_err(|_| {
            BillingError::unprocessable(
                "RATED_DIFFERENCE_UNREPRESENTABLE",
                "The rated correction difference exceeds the supported decimal precision.",
            )
        })
}

fn decimal(value: &Value) -> anyhow::Result<Decimal> {
    let text = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("rated decimal must be a string"))?;
    Ok(Decimal::from_str_exact(text)?)
}

fn money(value: Decimal) -> Value {
    json!({"currency": "EUR", "value": value, "scale": value.scale()})
}

const INTERVAL_TRACE: &str = "quantity_trace";

pub(crate) fn delivery_lines(lines: &[Value]) -> Vec<Value> {
    lines.iter().map(delivery_line).collect()
}

pub(crate) fn delivery_line(line: &Value) -> Value {
    let mut public = line.clone();
    if let Some(energy) = public
        .pointer_mut("/extensions/energy")
        .and_then(Value::as_object_mut)
    {
        energy.remove(INTERVAL_TRACE);
    }
    public
}

/// Compare Konto's bill label with the transition sealed in the local evidence.
pub(crate) fn correction_kind(line: &Value) -> Option<&'static str> {
    line.get("corrects")?.as_str()?;
    let energy = &line["extensions"]["energy"];
    Some(
        if energy
            .get("replacement_evidence_digest")
            .is_some_and(Value::is_null)
        {
            "reversal"
        } else if energy["reversal_reference"].is_string() {
            "rerating"
        } else {
            "difference"
        },
    )
}

fn evidence_document(line: &Value) -> Value {
    let mut content = delivery_line(line);
    if let Some(fields) = content.as_object_mut() {
        fields.remove("rating_evidence_digest");
    }
    let mut evidence = json!({"profile":"de.mako.rating-evidence@1","content":content});
    if let Some(trace) = line.pointer("/extensions/energy/quantity_trace") {
        evidence["trace"] = trace.clone();
    }
    evidence
}

pub(crate) fn attach_sharing_trace(line: &mut Value, input: &Value) -> anyhow::Result<()> {
    let mut trace = input.clone();
    let mut sum = ExactDecimal::ZERO;
    for value in trace["values"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("missing sharing values"))?
    {
        let signed = -decimal(value)?;
        sum = sum.checked_add(signed.into())?;
        *value = json!(signed.normalize().to_string());
    }
    anyhow::ensure!(
        sum.value() == decimal(&line["quantity"]["value"])?
            && trace["unit"] == line["quantity"]["unit"],
        "sharing trace does not explain the rated quantity"
    );
    line["extensions"]["energy"][INTERVAL_TRACE] = trace;
    line["rating_evidence_digest"] = json!(evidence_digest(line)?);
    Ok(())
}

fn evidence_digest(content: &Value) -> anyhow::Result<String> {
    document_digest(&evidence_document(content))
}

// XRechnung 3.0.2 §§ 11.33, 12.4.1–4, 12.4.7, pp. 62, 70–73, 76.
// Billingd emits two VATEX codes (Peppol BIS Billing 3.0 P0105, P0107) and text for E.
fn valid_tax_reason(line: &Value) -> bool {
    use energy_billing::en16931_map::{VATEX_OUT_OF_SCOPE, VATEX_REVERSE_CHARGE};
    let expected = match line["tax_category"].as_str() {
        Some("S" | "Z") => return line.get("tax_exemption").is_none(),
        Some("E") => None,
        Some("AE") => Some(VATEX_REVERSE_CHARGE),
        Some("O") => Some(VATEX_OUT_OF_SCOPE),
        _ => return false,
    };
    let Some(reason) = line["tax_exemption"].as_object() else {
        return false;
    };
    !reason.is_empty()
        && reason.iter().all(|(key, value)| match key.as_str() {
            "text" => value
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 200),
            "code" => expected.is_some_and(|code| value == code),
            _ => false,
        })
}

#[must_use = "a mismatched digest invalidates the rating evidence"]
pub(crate) fn evidence_matches(line: &Value) -> anyhow::Result<bool> {
    Ok(valid_tax_reason(line) && line["rating_evidence_digest"] == evidence_digest(line)?)
}

#[must_use = "only verified evidence may be issued or returned"]
pub(crate) fn verified_evidence(line: &Value) -> BillingResult<Value> {
    let document = evidence_document(line);
    if !valid_tax_reason(line) || line["rating_evidence_digest"] != document_digest(&document)? {
        return Err(BillingError::conflict(
            "RATING_EVIDENCE_MISMATCH",
            "The rated charge does not match its stored evidence digest.",
        ));
    }
    Ok(document)
}

fn document_digest(content: &Value) -> anyhow::Result<String> {
    fn exact(value: &Value) -> bool {
        match value {
            Value::Number(n) => n.as_i64().is_some_and(|i| i.unsigned_abs() <= (1 << 53)),
            Value::Object(o) => o.values().all(exact),
            Value::Array(a) => a.iter().all(exact),
            _ => true,
        }
    }
    anyhow::ensure!(
        exact(content),
        "rating evidence contains an inexact JSON number"
    );
    Ok(format!("sha256:{}", crate::nachrechnen::seal(content)?))
}

const PUBLIC_FEE_SECTION: &str = "energy.public-fee";

pub(crate) fn split_public_fees(lines: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    lines
        .into_iter()
        .partition(|line| line["section"] == PUBLIC_FEE_SECTION)
}

#[must_use = "rating evidence must be serializable"]
pub(crate) fn documents(period: &energy_billing::RatedPeriod) -> anyhow::Result<Vec<Value>> {
    period
        .charges()
        .map(|charge| document(charge, period.contract_id()))
        .collect()
}

fn document(charge: &RatedCharge, contract_id: Option<&str>) -> anyhow::Result<Value> {
    let p = &charge.position;
    let source_reference = contract_id.map(|id| format!("mako:vertrag/{id}"));
    let section = if p.is_public_law_fee() {
        PUBLIC_FEE_SECTION
    } else if p.is_out_of_scope() && p.category == energy_billing::PositionCategory::Fee {
        "fees"
    } else {
        "energy"
    };
    let mut doc = json!({
        "profile": "rated-charge@1", "client_reference": charge.reference,
        "source_reference": source_reference.as_deref().unwrap_or(&charge.source), "product": charge.product,
        "section": section,
        "service_period": {"from": charge.period.from().to_string(), "to": charge.period.to().to_string(), "zone": "Europe/Berlin"},
        "net_amount": money(p.net_eur), "tax_rate": charge.tax_rate, "tax_category": charge.tax_category.code(),
        "description": p.description,
        "extensions": {"energy":{
            "source_digest":charge.evidence_digest, "quantity":p.quantity, "unit":p.unit, "unit_price_eur":p.unit_price_eur,
            "category":p.category, "legal_basis":p.legal_basis, "tags":p.tags, "trace":p.trace
        }}
    });
    let (qty, price) = if p.unit_price_eur.is_sign_negative() {
        (-p.quantity, -p.unit_price_eur)
    } else {
        (p.quantity, p.unit_price_eur)
    };
    if billing::exact::mul(qty, price).is_ok_and(|amount| amount == p.net_eur) {
        doc["quantity"] =
            json!({"value": qty, "unit": energy_billing::en16931_map::unece_unit(&p.unit)});
        doc["unit_price"] = money(price);
    }
    match charge.tax_category {
        VatCategory::OutOfScope => {
            doc["tax_exemption"] = json!({"code":energy_billing::en16931_map::VATEX_OUT_OF_SCOPE,"text":energy_billing::en16931_map::OUT_OF_SCOPE_REASON})
        }
        VatCategory::ReverseCharge => {
            doc["tax_exemption"] = json!({"code":energy_billing::en16931_map::VATEX_REVERSE_CHARGE,"text":energy_billing::en16931_map::SECT13B_EXEMPTION_REASON})
        }
        VatCategory::Exempt => doc["tax_exemption"] = json!({"text": p.vat_exemption()}),
        VatCategory::Standard | VatCategory::ZeroRated => {}
    }
    anyhow::ensure!(valid_tax_reason(&doc), "invalid rated charge VAT exemption");
    doc["rating_evidence_digest"] = json!(evidence_digest(&doc)?);
    Ok(doc)
}

/// A rebill is a distinct issuance of a previously cancelled source line.
pub(crate) fn reissue(line: &mut Value, record_id: uuid::Uuid) -> anyhow::Result<()> {
    fresh_reference(line, record_id, "reissue")
}

fn fresh_reference(line: &mut Value, record_id: uuid::Uuid, operation: &str) -> anyhow::Result<()> {
    let identity =
        crate::nachrechnen::seal(&json!([operation, line["client_reference"], record_id]))?;
    let source_line = reference(line)?.to_owned();
    let energy = line
        .pointer_mut("/extensions/energy")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("rated energy line lacks its evidence"))?;
    energy.insert("source_line".into(), json!(source_line));
    let doc = line
        .as_object_mut()
        .expect("energy evidence belongs to a rated charge");
    doc.insert(
        "client_reference".into(),
        json!(format!("sha256:{identity}")),
    );
    doc.remove("rating_evidence_digest");
    line["rating_evidence_digest"] = json!(evidence_digest(line)?);
    Ok(())
}

/// Apply a replacement amount to one immutable rated line. A full reversal replaces it with zero.
fn adjustment(
    original: &Value,
    new_net: Decimal,
    new_quantity: Option<Decimal>,
    reason: &str,
) -> BillingResult<Value> {
    let reference = original["client_reference"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("stored rated charge has no reference"))?;
    let previous = decimal(&original["net_amount"]["value"])?;
    let net_delta = difference(new_net, previous)?;
    let mut corrected = original.clone();
    corrected["corrects"] = json!(reference);
    corrected["description"] = json!(reason);
    corrected["net_amount"] = money(net_delta.value());
    let delta_quantity = match (new_quantity, original.get("quantity")) {
        (Some(quantity), Some(previous)) => {
            Some(difference(quantity, decimal(&previous["value"])?)?)
        }
        _ => None,
    };
    let unchanged_price = original
        .get("unit_price")
        .map(|price| decimal(&price["value"]))
        .transpose()?;
    match (delta_quantity, unchanged_price) {
        (Some(quantity), Some(price))
            if quantity
                .checked_mul(price.into())
                .is_ok_and(|amount| amount == net_delta) =>
        {
            corrected["quantity"]["value"] = json!(quantity.value());
        }
        (None, None) => {}
        _ => {
            return Err(BillingError::unprocessable(
                "RATED_DIFFERENCE_UNREPRESENTABLE",
                "The quantity at the booked price does not explain the correction.",
            ));
        }
    }
    // The original energy trace describes the original line, not its difference.
    corrected
        .as_object_mut()
        .expect("stored line is an object")
        .remove("extensions");
    let identity = crate::nachrechnen::seal(&json!([
        "correction",
        reference,
        original["rating_evidence_digest"],
        new_net,
        new_quantity,
        reason
    ]))?;
    corrected["client_reference"] = json!(format!("sha256:{identity}"));
    corrected
        .as_object_mut()
        .expect("stored line is an object")
        .remove("rating_evidence_digest");
    if let Some(mut trace) = original
        .pointer("/extensions/energy/quantity_trace")
        .cloned()
        && new_quantity == Some(Decimal::ZERO)
        && corrected.get("quantity").is_some()
        && let Some(values) = trace["values"].as_array_mut()
    {
        values.fill(json!("0"));
        corrected["extensions"]["energy"][INTERVAL_TRACE] = trace;
    }
    if new_quantity.unwrap_or(new_net).is_zero() {
        corrected["extensions"]["energy"]["replacement_evidence_digest"] = Value::Null;
    }
    corrected["rating_evidence_digest"] = json!(evidence_digest(&corrected)?);
    Ok(corrected)
}

fn reverse(original: &Value, reason: &str) -> BillingResult<Value> {
    adjustment(
        original,
        Decimal::ZERO,
        original.get("quantity").map(|_| Decimal::ZERO),
        reason,
    )
}

/// Latest valuation and the immutable charge the account originally booked.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct ChargeBasis {
    valuation: Value,
    booked: String,
    latest: String,
    negative: Option<bool>,
    corrections: usize,
}

type Basis = std::collections::BTreeMap<String, ChargeBasis>;

fn reference(line: &Value) -> anyhow::Result<&str> {
    line["client_reference"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("rated line lacks a reference"))
}

fn basis(record: &crate::pg::BillingRecordRow) -> anyhow::Result<Basis> {
    if let Some(saved) = &record.rating_basis {
        return Ok(saved.0.clone());
    }
    let mut entries = Basis::new();
    for line in record.rated_charges.iter() {
        let booked = reference(line)?;
        let key = line["extensions"]["energy"]["source_line"]
            .as_str()
            .unwrap_or(booked);
        anyhow::ensure!(
            entries
                .insert(key.into(), ChargeBasis::new(line.clone())?)
                .is_none(),
            "duplicate rated source line"
        );
    }
    Ok(entries)
}

pub(crate) fn booked_tax_rates(
    record: &crate::pg::BillingRecordRow,
) -> anyhow::Result<std::collections::BTreeMap<String, Decimal>> {
    basis(record)?
        .into_iter()
        .filter(|(_, basis)| basis.valuation["tax_category"] == "S")
        .map(|(source, basis)| Ok((source, decimal(&basis.valuation["tax_rate"])?)))
        .collect()
}

fn balance(line: &Value) -> anyhow::Result<Decimal> {
    decimal(
        line.pointer("/quantity/value")
            .unwrap_or(&line["net_amount"]["value"]),
    )
}

impl ChargeBasis {
    fn new(line: Value) -> anyhow::Result<Self> {
        let booked = reference(&line)?.to_owned();
        let initial = balance(&line)?;
        Ok(Self {
            latest: booked.clone(),
            booked,
            valuation: line,
            negative: (!initial.is_zero()).then(|| initial.is_sign_negative()),
            corrections: 0,
        })
    }

    fn advance(&mut self, line: Value, movements: &[Value]) -> anyhow::Result<()> {
        if let Some(last) = movements.last() {
            self.latest = reference(last)?.to_owned();
            self.corrections += movements.len();
        }
        let amount = balance(&line)?;
        if !amount.is_zero() {
            self.negative.get_or_insert(amount.is_sign_negative());
        }
        self.valuation = line;
        Ok(())
    }

    fn check_capacity(&self, count: usize) -> BillingResult<()> {
        if self.corrections.saturating_add(count) > 100 {
            return Err(BillingError::unprocessable(
                "RATED_CORRECTION_LIMIT",
                "The correction would exceed Konto's limit of 100 movements per line.",
            ));
        }
        Ok(())
    }

    fn revise(
        &self,
        line: &Value,
        record_id: uuid::Uuid,
        reason: &str,
    ) -> BillingResult<Vec<Value>> {
        let price = |v: &Value| {
            v.get("unit_price")
                .map(|p| decimal(&p["value"]))
                .transpose()
        };
        let before = balance(&self.valuation)?;
        let after = balance(line)?;
        if !after.is_zero()
            && self
                .negative
                .is_some_and(|negative| negative != after.is_sign_negative())
        {
            return Err(BillingError::unprocessable(
                "RATED_CORRECTION_CROSSES_ZERO",
                "A correction cannot change the sign of a booked line.",
            ));
        }
        if after.is_zero() && !before.is_zero() {
            return Ok(self
                .difference(None, record_id, reason)?
                .into_iter()
                .collect());
        }
        if price(&self.valuation)? == price(line)? || before.is_zero() && after.is_zero() {
            return Ok(self
                .difference(Some(line), record_id, reason)?
                .into_iter()
                .collect());
        }
        // Konto applies each movement in order at the price of the outstanding quantity.
        let mut movements = Vec::with_capacity(2);
        let mut rating = line.clone();
        if !before.is_zero()
            && let Some(reversal) = self.difference(None, record_id, reason)?
        {
            rating["extensions"]["energy"]["reversal_reference"] =
                reversal["client_reference"].clone();
            movements.push(reversal);
        }
        self.check_capacity(movements.len() + 1)?;
        rating["extensions"]["energy"]["previous_reference"] = match movements.last() {
            Some(reversal) => reversal["client_reference"].clone(),
            None => json!(self.latest),
        };
        rating["corrects"] = json!(self.booked);
        fresh_reference(&mut rating, record_id, "reprice")?;
        movements.push(rating);
        Ok(movements)
    }

    fn difference(
        &self,
        next: Option<&Value>,
        record_id: uuid::Uuid,
        reason: &str,
    ) -> BillingResult<Option<Value>> {
        let amount = |line: &Value| decimal(&line["net_amount"]["value"]);
        let quantity = |line: &Value| {
            line.get("quantity")
                .map(|q| decimal(&q["value"]))
                .transpose()
        };
        let (net, qty) = if let Some(line) = next {
            let net = amount(line)?;
            let qty = quantity(line)?;
            if net == amount(&self.valuation)?
                && qty == quantity(&self.valuation)?
                && line.pointer("/extensions/energy/quantity_trace")
                    == self.valuation.pointer("/extensions/energy/quantity_trace")
            {
                return Ok(None);
            }
            (net, qty)
        } else {
            (
                Decimal::ZERO,
                self.valuation.get("quantity").map(|_| Decimal::ZERO),
            )
        };
        if next.is_none()
            && quantity(&self.valuation)?
                .unwrap_or(amount(&self.valuation)?)
                .is_zero()
        {
            return Ok(None);
        }
        self.check_capacity(1)?;
        let mut delta = adjustment(&self.valuation, net, qty, reason)?;
        let identity = crate::nachrechnen::seal(&json!([
            record_id,
            self.booked,
            delta["client_reference"],
            next.map(|line| &line["rating_evidence_digest"])
        ]))?;
        let replacement_trace = match next {
            Some(line) => line.pointer("/extensions/energy/quantity_trace").cloned(),
            None => delta.pointer("/extensions/energy/quantity_trace").cloned(),
        };
        delta["extensions"] = json!({"energy": {
            "previous_reference": self.latest,
            "previous_evidence_digest": self.valuation["rating_evidence_digest"],
            "replacement_evidence_digest": next.map(|v| &v["rating_evidence_digest"])
        }});
        if let Some(trace) = replacement_trace
            && delta.get("quantity").is_some()
        {
            delta["extensions"]["energy"][INTERVAL_TRACE] = trace;
        }
        delta["corrects"] = json!(self.booked);
        delta["client_reference"] = json!(format!("sha256:{identity}"));
        delta
            .as_object_mut()
            .expect("rated charge")
            .remove("rating_evidence_digest");
        delta["rating_evidence_digest"] = json!(evidence_digest(&delta)?);
        Ok(Some(delta))
    }
}

pub(crate) fn reverse_record(
    record: &crate::pg::BillingRecordRow,
    reason: &str,
) -> BillingResult<Vec<Value>> {
    if record.rating_basis.is_none() {
        return record
            .rated_charges
            .iter()
            .map(|line| reverse(line, reason))
            .collect();
    }
    basis(record)?
        .into_values()
        .filter_map(|entry| entry.difference(None, record.id, reason).transpose())
        .collect()
}

fn same_booking(old: &Value, new: &Value) -> anyhow::Result<bool> {
    // The shared profile allows the omitted O rate and its numeric zero representation.
    fn rate(line: &Value) -> anyhow::Result<Decimal> {
        if line["tax_category"] == "O" && line.get("tax_rate").is_none() {
            return Ok(Decimal::ZERO);
        }
        let rate = decimal(&line["tax_rate"])?;
        anyhow::ensure!(
            line["tax_category"] != "O" || rate.is_zero(),
            "a category O charge carries a nonzero VAT rate"
        );
        Ok(rate)
    }
    Ok(old["tax_category"] == new["tax_category"]
        && rate(old)? == rate(new)?
        && old["section"] == new["section"]
        && old["source_reference"] == new["source_reference"]
        && old["tax_exemption"] == new["tax_exemption"]
        && old["extensions"]["energy"]["category"] == new["extensions"]["energy"]["category"]
        && old["quantity"]["unit"] == new["quantity"]["unit"])
}

/// Compute account movements against the preceding valuation. Tax changes close the old line and open a new one.
pub(crate) fn rerate(
    record: &crate::pg::BillingRecordRow,
    next: Vec<Value>,
    reason: &str,
) -> BillingResult<(Vec<Value>, Basis)> {
    let mut previous = basis(record)?;
    let mut current = Basis::new();
    let mut movements = Vec::new();
    for mut line in next {
        let key = reference(&line)?.to_owned();
        let prior = previous.remove(&key);
        let basis = match prior {
            Some(mut entry) if same_booking(&entry.valuation, &line)? => {
                let revisions = entry.revise(&line, record.id, reason)?;
                entry.advance(line, &revisions)?;
                movements.extend(revisions);
                entry
            }
            other => {
                if let Some(entry) = other {
                    movements.extend(entry.difference(None, record.id, reason)?);
                }
                fresh_reference(&mut line, record.id, "replacement")?;
                movements.push(line.clone());
                ChargeBasis::new(line)?
            }
        };
        if current.insert(key, basis).is_some() {
            return Err(anyhow::anyhow!("duplicate replacement source line").into());
        }
    }
    for entry in previous.into_values() {
        movements.extend(entry.difference(None, record.id, reason)?);
    }
    Ok((movements, current))
}

#[cfg(test)]
mod tests {
    use super::*;
    use energy_billing::{
        BillingContext, BillingPeriod, BillingPosition, PositionCategory, RatedPeriod,
    };
    use energy_billing::{EnergyShareMeterInput, GridInput, MeterInput, Product, Quantities};

    #[test]
    fn issued_sharing_evidence_binds_the_signed_quarters_and_reverses_the_full_trace() {
        let mut line = json!({"client_reference":"r1","extensions":{"energy":{}},"tax_category":"S","tax_rate":"0.19",
            "quantity":{"unit":"KWH","value":"-3"},"unit_price":money(Decimal::ONE),"net_amount":money(Decimal::from(-3))});
        let input = json!({"from":"2026-07-01T22:00:00Z","step_minutes":15,"unit":"KWH","values":["1","2"]});
        attach_sharing_trace(&mut line, &input).unwrap();
        let evidence = evidence_document(&line);
        assert_eq!(evidence["trace"]["values"], json!(["-1", "-2"]));
        assert_eq!(
            line["rating_evidence_digest"],
            format!("sha256:{}", crate::nachrechnen::seal(&evidence).unwrap())
        );
        assert!(
            delivery_line(&line)
                .pointer("/extensions/energy/quantity_trace")
                .is_none()
        );
        let reversal = reverse(&line, "cancel").unwrap();
        assert_eq!(
            evidence_document(&reversal)["trace"]["values"],
            json!(["0", "0"])
        );
        assert_eq!(reversal["quantity"]["value"], "3");
        let mut recomputed = line.clone();
        let mut input = input;
        input["values"] = json!(["2", "1"]);
        attach_sharing_trace(&mut recomputed, &input).unwrap();
        assert!(same_booking(&line, &recomputed).unwrap());
    }

    #[derive(serde::Deserialize)]
    struct Inputs {
        tenant: String,
        malo_id: String,
        lf_mp_id: String,
        period_from: time::Date,
        period_to: time::Date,
        standard_vat: Decimal,
        sharing: Sharing,
        reverse_charge: Line,
        not_subject: Line,
        correction: Correction,
    }
    #[derive(serde::Deserialize)]
    struct Sharing {
        source: String,
        product: Product,
        metered_kwh: Decimal,
        allocated_kwh: Decimal,
        community: String,
    }
    #[derive(serde::Deserialize)]
    struct Line {
        contract_id: Option<String>,
        product: String,
        source: String,
        description: String,
        quantity: Decimal,
        unit: String,
        unit_price: Decimal,
    }
    #[derive(serde::Deserialize)]
    struct Correction {
        allocated_kwh: Decimal,
        reason: String,
    }
    impl Inputs {
        fn context(&self, contract: Option<&str>) -> BillingContext {
            let mut ctx = BillingContext {
                malo_id: self.malo_id.clone(),
                lf_mp_id: self.lf_mp_id.clone(),
                contract_id: contract.map(str::to_owned),
                period: BillingPeriod::new(self.period_from, self.period_to).unwrap(),
                ..Default::default()
            };
            ctx.regulatory_rates.mwst_rate = self.standard_vat;
            ctx
        }

        fn priced(
            &self,
            line: &Line,
            category: PositionCategory,
            classify: fn(BillingPosition) -> BillingPosition,
        ) -> Value {
            let pos = BillingPosition::debit(
                &line.description,
                line.quantity,
                &line.unit,
                line.unit_price,
                category,
            )
            .unwrap();
            let rated = RatedPeriod::from_priced_positions(
                &self.tenant,
                &line.product,
                self.context(line.contract_id.as_deref()),
                vec![(line.source.clone(), classify(pos))],
            )
            .unwrap();
            documents(&rated).unwrap().pop().unwrap()
        }

        fn sharing_charge(&self, allocated_kwh: Decimal) -> Value {
            let quantities = Quantities {
                electricity: Some(MeterInput {
                    arbeitsmenge_kwh: self.sharing.metered_kwh,
                    ..Default::default()
                }),
                energy_share: Some(EnergyShareMeterInput {
                    allocated_kwh,
                    gemeinschaft_id: Some(self.sharing.community.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let rated = self
                .sharing
                .product
                .rate(
                    &self.tenant,
                    self.context(Some(&self.sharing.source)),
                    &GridInput::default(),
                    &quantities,
                )
                .unwrap();
            let line = rated
                .charges()
                .find(|c| c.position.category == PositionCategory::EnergyShare)
                .unwrap();
            document(line, rated.contract_id()).unwrap()
        }
    }

    #[test]
    fn a_delta_must_fit_without_rounding_away_a_fraction() {
        use rust_decimal::dec;
        let refused = difference(Decimal::MAX, dec!(0.1)).unwrap_err();
        assert_eq!(
            refused.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(refused.code(), "RATED_DIFFERENCE_UNREPRESENTABLE");
        assert!(difference(Decimal::MIN, dec!(-0.1)).is_err());
        assert_eq!(
            difference(dec!(0.000), dec!(0.123)).unwrap().value(),
            dec!(-0.123)
        );
        assert_eq!(
            difference(Decimal::MAX, Decimal::MAX).unwrap(),
            ExactDecimal::ZERO
        );
    }

    #[test]
    fn rounded_products_cannot_explain_a_charge_or_its_difference() {
        let mut inputs: Inputs =
            serde_json::from_str(include_str!("../tests/fixtures/rating-inputs.json")).unwrap();
        let tiny = Decimal::new(1, 28);
        // Even the largest supported fixed scale cannot carry this exact wire value.
        assert!(billing::Amount::<18>::from_decimal(tiny).is_err());
        inputs.reverse_charge.unit_price = Decimal::new(5, 1);
        let refused = BillingPosition::debit(
            "Supply",
            tiny,
            "kWh",
            inputs.reverse_charge.unit_price,
            PositionCategory::Commodity,
        )
        .unwrap_err();
        assert_eq!(refused.code(), "RATED_PRODUCT_UNREPRESENTABLE");
        let priced = |inputs: &Inputs| {
            inputs.priced(
                &inputs.reverse_charge,
                PositionCategory::Commodity,
                BillingPosition::with_reverse_charge,
            )
        };
        inputs.reverse_charge.quantity = tiny + tiny;
        let exact = priced(&inputs);
        assert_eq!(decimal(&exact["net_amount"]["value"]).unwrap(), tiny);
        assert!(exact.get("unit_price").is_some());
        let refusal =
            adjustment(&exact, tiny, Some(tiny + tiny + tiny), "Revised reading").unwrap_err();
        assert_eq!(refusal.code(), "RATED_DIFFERENCE_UNREPRESENTABLE");
    }

    #[test]
    fn vat_precision_alone_keeps_the_original_booking() {
        let mut line: Value =
            serde_json::from_str(include_str!("../tests/fixtures/rating/sharing.json")).unwrap();
        let original = line.clone();
        line["tax_rate"] = json!("0.190");
        assert!(same_booking(&original, &line).unwrap());
        line["tax_rate"] = json!("0.07");
        assert!(!same_booking(&original, &line).unwrap());
        line["tax_rate"] = json!(0.19);
        assert!(same_booking(&original, &line).is_err());
    }

    #[test]
    fn the_evidence_digest_covers_extensions_and_refuses_inexact_numbers() {
        let left: Value =
            serde_json::from_str(r#"{"extensions":{"z":true,"a":1}, "id":"x"}"#).unwrap();
        let mut right = json!({"id":"x","extensions":{"a":1,"z":true}});
        assert_eq!(
            evidence_digest(&left).unwrap(),
            evidence_digest(&right).unwrap()
        );
        right["extensions"]["a"] = json!(2);
        assert_ne!(
            evidence_digest(&left).unwrap(),
            evidence_digest(&right).unwrap()
        );
        for limit in [-(1_i64 << 53), 1_i64 << 53] {
            assert!(evidence_digest(&json!([limit])).is_ok());
            assert!(evidence_digest(&json!([limit + limit.signum()])).is_err());
        }
        assert!(evidence_digest(&json!({"extensions":[1.0]})).is_err());
    }

    // The consumer verifies these movements over REST and signed events in a temporary checkout.
    #[test]
    #[ignore = "requires Konto's fixture from just check-konto-bills"]
    fn konto_revision_fixture() {
        let path = std::env::var("MAKO_KONTO_REVISIONS").expect("use just check-konto-bills");
        let mut fixture: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mut initial = fixture["original"]["charge"].clone();
        initial["extensions"]["energy"][INTERVAL_TRACE] =
            fixture["original"]["evidence"]["trace"].clone();
        initial["rating_evidence_digest"] = json!(evidence_digest(&initial).unwrap());
        fixture["original"]["charge"] = delivery_line(&initial);
        fixture["original"]["evidence"] = evidence_document(&initial);
        let mut entry = ChargeBasis::new(initial).unwrap();
        let mut repriced = Vec::new();
        for step in fixture["corrections"].as_array_mut().unwrap() {
            let mut next = entry.valuation.clone();
            let trace = step["evidence"]["trace"].clone();
            let amount = trace["values"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| decimal(v).unwrap())
                .sum::<Decimal>();
            next["quantity"]["value"] = json!(amount);
            next["net_amount"] = money(
                billing::exact::mul(amount, decimal(&next["unit_price"]["value"]).unwrap())
                    .unwrap(),
            );
            next["extensions"]["energy"][INTERVAL_TRACE] = trace;
            next["rating_evidence_digest"] = json!(evidence_digest(&next).unwrap());
            let id = uuid::Uuid::from_u128(u128::from(step["position"].as_u64().unwrap()));
            let lines = entry.revise(&next, id, "Revised reading").unwrap();
            assert_eq!(lines.len(), 1);
            let line = &lines[0];
            assert_eq!(
                line["quantity"]["value"],
                step["charge"]["quantity"]["value"]
            );
            assert_eq!(line["corrects"], step["charge"]["corrects"]);
            step["charge"] = delivery_line(line);
            step["evidence"] = evidence_document(line);
            entry.advance(next, &lines).unwrap();
            if step["position"] == 1 {
                let mut new_price = entry.valuation.clone();
                let price = rust_decimal::dec!(0.318);
                new_price["unit_price"] = money(price);
                new_price["net_amount"] = money(billing::exact::mul(amount, price).unwrap());
                new_price["rating_evidence_digest"] = json!(evidence_digest(&new_price).unwrap());
                for movement in entry
                    .revise(&new_price, uuid::Uuid::from_u128(4), "Price change")
                    .unwrap()
                {
                    repriced.push(json!({"charge":delivery_line(&movement),"evidence":evidence_document(&movement)}));
                }
            }
        }
        fixture["repriced"] = json!(repriced);
        println!("KONTO_FIXTURE={fixture}");
    }

    #[test]
    fn revisions_keep_the_original_and_reprice_the_outstanding_quantity_in_order() {
        let rated = |quantity: i64, price: i64| {
            let mut line = json!({"client_reference":"source", "extensions":{"energy":{}},
                "quantity":{"unit":"KWH","value":quantity.to_string()},
                "unit_price":money(Decimal::from(price)), "net_amount":money(Decimal::from(price * quantity))});
            let input = json!({"from":"2026-07-01T22:00:00Z","step_minutes":15,"unit":"KWH","values":[(-quantity).to_string()]});
            attach_sharing_trace(&mut line, &input).unwrap();
            line
        };
        let mut initial = rated(10, 2);
        initial["client_reference"] = json!("original");
        let mut entry = ChargeBasis::new(initial).unwrap();
        let mut total = Decimal::from(20);
        for (quantity, price, expected) in [
            (20, 2, vec![10]),
            (10, 2, vec![-10]),
            (0, 2, vec![-10]),
            (12, 2, vec![12]),
            (15, 3, vec![-12, 15]),
            (14, 3, vec![-1]),
            (14, 4, vec![-14, 14]),
        ] {
            let next = rated(quantity, price);
            let id = uuid::Uuid::new_v4();
            let lines = entry.revise(&next, id, "revision").unwrap();
            assert_eq!(lines, entry.revise(&next, id, "revision").unwrap());
            assert_eq!(lines.len(), expected.len());
            for (line, delta) in lines.iter().zip(expected) {
                assert_eq!(line["corrects"], "original");
                assert_eq!(line["quantity"]["value"], delta.to_string());
                assert_eq!(
                    line["rating_evidence_digest"],
                    evidence_digest(line).unwrap()
                );
                total += decimal(&line["net_amount"]["value"]).unwrap();
            }
            if lines.len() == 2 {
                assert_eq!(correction_kind(&lines[0]), Some("reversal"));
                assert_eq!(correction_kind(&lines[1]), Some("rerating"));
                assert_eq!(lines[0]["unit_price"], entry.valuation["unit_price"]);
                assert_eq!(lines[1]["unit_price"], next["unit_price"]);
                assert_eq!(
                    evidence_document(&lines[0])["trace"]["values"],
                    json!(["0"])
                );
                assert_eq!(
                    lines[1]["extensions"]["energy"]["reversal_reference"],
                    lines[0]["client_reference"]
                );
            }
            if lines.len() == 1 {
                assert_eq!(
                    correction_kind(&lines[0]),
                    Some(if quantity == 0 {
                        "reversal"
                    } else {
                        "difference"
                    })
                );
            }
            assert_eq!(
                evidence_document(lines.last().unwrap())["trace"]["values"],
                json!([quantity.to_string()])
            );
            assert_eq!(total, Decimal::from(quantity * price));
            assert_eq!(
                lines[0]["extensions"]["energy"]["previous_reference"],
                entry.latest
            );
            entry.advance(next, &lines).unwrap();
            if quantity == 0 {
                assert!(entry.revise(&rated(-1, 2), id, "revision").is_err());
            }
        }
        entry.corrections = 99;
        assert!(
            entry
                .revise(&rated(14, 5), uuid::Uuid::new_v4(), "revision")
                .is_err()
        );
        assert!(
            entry
                .revise(&rated(13, 4), uuid::Uuid::new_v4(), "revision")
                .is_ok()
        );
        assert!(
            entry
                .revise(&rated(-1, 4), uuid::Uuid::new_v4(), "revision")
                .is_err()
        );
    }

    #[test]
    fn a_matching_digest_cannot_authorize_an_invalid_tax_reason() {
        for (category, reason) in [
            ("E", None),
            ("AE", None),
            ("O", None),
            ("S", Some(json!({"text":"reason"}))),
            ("Z", Some(json!({"text":"reason"}))),
            ("E", Some(json!({"text":"   "}))),
            ("AE", Some(json!({"code":"VATEX-EU-O"}))),
            ("O", Some(json!({"code":"VATEX-EU-AE"}))),
            ("O", Some(json!({}))),
        ] {
            let mut line = json!({"tax_category":category});
            if let Some(reason) = reason {
                line["tax_exemption"] = reason;
            }
            line["rating_evidence_digest"] = json!(evidence_digest(&line).unwrap());
            assert!(!evidence_matches(&line).unwrap());
            assert!(verified_evidence(&line).is_err());
        }
    }

    #[test]
    fn successive_sharing_allocations_reconcile_to_the_last_credit() {
        let inputs: Inputs =
            serde_json::from_str(include_str!("../tests/fixtures/rating-inputs.json")).unwrap();
        let rating = |quantity| {
            let mut line = inputs.sharing_charge(quantity);
            attach_sharing_trace(
                &mut line,
                &json!({
                    "from":"2026-06-30T22:00:00Z", "step_minutes":15, "unit":"KWH",
                    "values":[quantity.to_string()]
                }),
            )
            .unwrap();
            line
        };
        let initial = rating(inputs.sharing.allocated_kwh);
        let mut total = decimal(&initial["net_amount"]["value"]).unwrap();
        let mut entry = ChargeBasis::new(initial).unwrap();
        for quantity in [inputs.correction.allocated_kwh, Decimal::from(100)] {
            let next = rating(quantity);
            assert!(same_booking(&entry.valuation, &next).unwrap());
            assert_eq!(next["client_reference"], entry.booked);
            let id = uuid::Uuid::new_v4();
            let lines = entry.revise(&next, id, "Allocation").unwrap();
            assert_eq!(lines, entry.revise(&next, id, "Allocation").unwrap());
            assert_eq!(lines.len(), 1);
            let delta = &lines[0];
            assert_eq!(delta["corrects"], entry.booked);
            assert_eq!(
                evidence_document(delta)["trace"],
                evidence_document(&next)["trace"]
            );
            total = billing::exact::add(total, decimal(&delta["net_amount"]["value"]).unwrap())
                .unwrap();
            assert_eq!(total, decimal(&next["net_amount"]["value"]).unwrap());
            entry.advance(next, &lines).unwrap();
        }
    }

    #[test]
    fn catalogue_cases_have_exact_amounts_tax_identity_and_correction_links() {
        let inputs: Inputs =
            serde_json::from_str(include_str!("../tests/fixtures/rating-inputs.json")).unwrap();
        let sharing = inputs.sharing_charge(inputs.sharing.allocated_kwh);
        let reverse_charge = inputs.priced(
            &inputs.reverse_charge,
            PositionCategory::Commodity,
            BillingPosition::with_reverse_charge,
        );
        let fee = inputs.priced(
            &inputs.not_subject,
            PositionCategory::Fee,
            BillingPosition::with_out_of_scope,
        );
        let levy = inputs.priced(
            &inputs.not_subject,
            PositionCategory::Fee,
            BillingPosition::with_public_law_fee,
        );
        assert_eq!(fee["section"], "fees");
        assert_eq!(levy["section"], "energy.public-fee");
        assert_eq!(
            split_public_fees(vec![fee.clone(), levy.clone()]),
            (vec![levy], vec![fee.clone()])
        );
        assert_eq!(fee["source_reference"], inputs.not_subject.source);
        assert_eq!(
            fee["tax_exemption"]["text"],
            energy_billing::en16931_map::OUT_OF_SCOPE_REASON
        );
        assert_eq!(sharing["source_reference"], "mako:vertrag/vertrag-7");
        assert_eq!(
            reverse_charge["source_reference"],
            sharing["source_reference"]
        );
        assert_ne!(
            reverse_charge["client_reference"],
            sharing["client_reference"]
        );
        let mut omitted = fee.clone();
        omitted.as_object_mut().unwrap().remove("tax_rate");
        assert!(same_booking(&omitted, &fee).unwrap());
        omitted["tax_rate"] = json!("0.19");
        assert!(same_booking(&omitted, &fee).is_err());
        let exempt = inputs.priced(&inputs.reverse_charge, PositionCategory::Commodity, |p| {
            p.with_tax_rate(Decimal::ZERO)
                .with_tag("kleinunternehmer-19-ustg")
        });
        assert_eq!(exempt["tax_category"], "E");
        assert!(
            exempt["tax_exemption"]["text"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
        );
        assert!(sharing.get("tax_exemption").is_none());
        let zero = inputs.priced(&inputs.reverse_charge, PositionCategory::Commodity, |p| {
            p.with_tax_rate(Decimal::ZERO)
        });
        assert_eq!(zero["tax_category"], "Z");
        assert!(zero.get("tax_exemption").is_none());
        let replacement = inputs.sharing_charge(inputs.correction.allocated_kwh);
        let correction = adjustment(
            &sharing,
            serde_json::from_value(replacement["net_amount"]["value"].clone()).unwrap(),
            Some(serde_json::from_value(replacement["quantity"]["value"].clone()).unwrap()),
            &inputs.correction.reason,
        )
        .unwrap();
        assert_eq!(correction["corrects"], sharing["client_reference"]);
        assert_eq!(correction["source_reference"], sharing["source_reference"]);
        assert_ne!(correction["client_reference"], sharing["client_reference"]);
        assert_eq!(correction["tax_category"], sharing["tax_category"]);
        assert_eq!(correction["tax_rate"], sharing["tax_rate"]);
        let amount = |line: &Value| {
            billing::Amount::<8>::from_decimal(decimal(&line["net_amount"]["value"]).unwrap())
                .unwrap()
        };
        assert_eq!(
            amount(&replacement).checked_sub(amount(&sharing)).unwrap(),
            amount(&correction)
        );
        assert_eq!(correction["net_amount"]["value"], "-0.78518532");
        assert_eq!(correction["quantity"]["value"], "-6.543211");
        assert_eq!(sharing["quantity"]["value"], "-123.456789");
        assert_eq!(sharing["unit_price"]["value"], "0.12");
        assert_eq!(reverse_charge["tax_exemption"]["code"], "VATEX-EU-AE");
        assert_eq!(fee["tax_exemption"]["code"], "VATEX-EU-O");
        for (name, doc) in [
            ("sharing", sharing),
            ("reverse-charge", reverse_charge),
            ("not-subject", fee),
            ("correction", correction),
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/rating")
                .join(format!("{name}.json"));
            if std::env::var_os("BLESS_RATING_FIXTURES").is_some() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(
                    &path,
                    format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()),
                )
                .unwrap();
            }
            let expected: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(doc, expected);
        }
    }
}
