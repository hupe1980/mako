//! Tenant-scoped MaLo data from the ERP. An address indexes a set of
//! locations. Only a unique match can supply a positive callback.

use energy_api::models::electricity::{
    IdentificationParameter, MaloIdentResultPositive, PostalAddress,
};
use energy_api::server::malo_ident::MaloRegistry;
use mako_engine::ids::TenantId;
use mako_engine::store_slatedb::{KvNamespace, SlateDbStore};
use time::OffsetDateTime;

// ── KV namespace constants ────────────────────────────────────────────────────

/// Primary MaLo record namespace: `mc/{tenant_id}/{malo_id}`.
const MC: KvNamespace = KvNamespace::new("mc/");
/// One membership per tenant, complete address digest and MaLo.
const MC_ADDR: KvNamespace = KvNamespace::new("mc_addr/");
/// One statistics record per tenant.
const MC_STAT: KvNamespace = KvNamespace::new("mc_stat/");
/// MaLo-ID identification result namespace: `mc_txres/{tenant_id}/{tx_id}`.
const MC_TXRES: KvNamespace = KvNamespace::new("mc_txres/");

// ── SlateDbMaloCache ──────────────────────────────────────────────────────────

/// MaLo master-data cache backed by the shared `SlateDbStore`.
///
/// All reads and writes use the `mc/` key prefix, which is reserved for this
/// cache and does not overlap with any `mako-engine` key space.
///
/// `Clone` is cheap — all clones share the underlying database handle.
#[derive(Clone)]
pub struct SlateDbMaloCache {
    store: SlateDbStore,
    /// The engine tenant every record is filed and read under.
    tenant: String,
}

impl SlateDbMaloCache {
    /// The cache of `tenant` over an existing shared store.
    #[must_use]
    pub fn new(store: SlateDbStore, tenant: TenantId) -> Self {
        Self {
            store,
            tenant: tenant.to_string(),
        }
    }

    // ── Write path (admin API) ────────────────────────────────────────────────

    /// Insert or overwrite a MaLo record.
    ///
    /// Also updates the secondary address index and the per-tenant statistics
    /// counters.
    ///
    /// # Errors
    ///
    /// Returns an error on storage failure.
    pub async fn upsert(&self, result: &MaloIdentResultPositive) -> Result<(), anyhow::Error> {
        self.replace(result.data_market_location.malo_id.as_ref(), Some(result))
            .await?;
        Ok(())
    }

    /// Remove one location and its address membership.
    ///
    /// # Errors
    /// Returns an error on storage failure.
    pub async fn remove(&self, malo_id: &str) -> anyhow::Result<bool> {
        self.replace(malo_id, None).await
    }

    async fn replace(
        &self,
        id: &str,
        record: Option<&MaloIdentResultPositive>,
    ) -> anyhow::Result<bool> {
        let tenant = self.tenant.as_str();
        let key = malo_suffix(tenant, id);
        let value = record.map(serde_json::to_vec).transpose()?;
        let membership = |r: &MaloIdentResultPositive| {
            let address = r
                .data_market_location
                .data_market_location_address
                .as_ref()?;
            Some(format!("{}{id}", address_prefix(tenant, address)?))
        };
        let next = record.and_then(membership);
        for _ in 0..8 {
            let previous = self.store.kv_get(MC, &key).await?;
            if previous.is_none() && record.is_none() {
                return Ok(false);
            }
            let old = previous
                .as_deref()
                .map(serde_json::from_slice)
                .transpose()?;
            let old_key = old.as_ref().and_then(membership);
            let snapshot = self.store.kv_get(MC_STAT, tenant).await?;
            let mut stats = self.decode_stats(snapshot.as_deref())?;
            if record.is_some() {
                if old.is_none() {
                    stats.count += 1;
                }
                stats.last_upsert = Some(OffsetDateTime::now_utc());
            } else {
                stats.count = stats
                    .count
                    .checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("inconsistent MaLo count"))?;
            }
            let updated = serde_json::to_vec(&stats)?;
            let expected = [
                (MC, key.as_str(), previous.as_deref()),
                (MC_STAT, tenant, snapshot.as_deref()),
            ];
            let mut writes = vec![
                (MC, key.as_str(), value.as_deref()),
                (MC_STAT, tenant, Some(updated.as_slice())),
            ];
            if old_key != next {
                if let Some(old) = &old_key {
                    writes.push((MC_ADDR, old, None));
                }
                if let Some(new) = &next {
                    writes.push((MC_ADDR, new, Some(id.as_bytes())));
                }
            }
            if self.store.kv_compare_exchange(&expected, &writes).await? {
                return Ok(true);
            }
        }
        anyhow::bail!("MaLo update conflict after repeated attempts")
    }

    /// Retrieve a single MaLo record by its 11-digit ID.
    ///
    /// # Errors
    ///
    /// Returns an error on storage failure or JSON deserialization failure.
    pub async fn get(
        &self,
        malo_id: &str,
    ) -> Result<Option<MaloIdentResultPositive>, anyhow::Error> {
        let suffix = malo_suffix(&self.tenant, malo_id);
        match self.store.kv_get(MC, &suffix).await? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    /// Return cache statistics for a tenant.
    ///
    /// # Errors
    ///
    /// Returns an error on storage failure.
    pub async fn stats(&self) -> Result<MaloCacheStats, anyhow::Error> {
        self.decode_stats(self.store.kv_get(MC_STAT, &self.tenant).await?.as_deref())
    }

    fn decode_stats(&self, bytes: Option<&[u8]>) -> anyhow::Result<MaloCacheStats> {
        match bytes {
            Some(data) => Ok(serde_json::from_slice(data)?),
            None => Ok(MaloCacheStats {
                tenant_id: self.tenant.clone(),
                count: 0,
                last_upsert: None,
            }),
        }
    }
}

// ── MaloRegistry impl ─────────────────────────────────────────────────────────

impl MaloRegistry for SlateDbMaloCache {
    async fn lookup(
        &self,
        tenant_id: &str,
        params: &IdentificationParameter,
    ) -> Result<Option<MaloIdentResultPositive>, energy_api::Error> {
        // The cache answers for its own tenant only; another tenant's question
        // finds nothing rather than this tenant's records.
        if tenant_id != self.tenant {
            return Ok(None);
        }
        let unavailable = |_| energy_api::Error::Http {
            status: 503,
            body: "MaLo cache unavailable".into(),
        };
        if let Some(id) = params
            .identification_parameter_id
            .as_ref()
            .and_then(|p| p.malo_id.as_ref())
        {
            return Ok(self
                .get(id.as_ref())
                .await
                .map_err(unavailable)?
                .filter(|r| matches_request(r, params)));
        }
        let Some(prefix) = params
            .identification_parameter_address
            .address
            .as_ref()
            .and_then(|a| address_prefix(tenant_id, a))
        else {
            return Ok(None);
        };
        let candidates = self
            .store
            .kv_scan_prefix_at(MC_ADDR, &prefix)
            .await
            .map_err(|e| unavailable(e.into()))?;
        let mut found = None;
        for (_, bytes) in candidates {
            let id = std::str::from_utf8(&bytes).map_err(|e| unavailable(e.into()))?;
            if let Some(record) = self.get(id).await.map_err(unavailable)?
                && matches_request(&record, params)
                && found.replace(record).is_some()
            {
                return Ok(None);
            }
        }
        Ok(found)
    }
}

#[must_use = "the continuation requires an unambiguous network operator"]
pub(crate) fn operator_at(
    result: &energy_api::models::electricity::MaloIdentResultPositive,
    at: OffsetDateTime,
) -> Result<&rubo4e::identifiers::MarktpartnerId, &'static str> {
    let parse = |s: &str| {
        OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
            .map_err(|_| "invalid MaLo-ID assignment timestamp")
    };
    let mut operator = None;
    for slice in &result
        .data_market_location
        .data_market_location_network_operators
    {
        let start = parse(&slice.execution_time_from)?;
        let end = slice
            .execution_time_until
            .as_deref()
            .map(parse)
            .transpose()?;
        if end.is_some_and(|until| until <= start) {
            return Err("invalid MaLo-ID assignment interval");
        }
        if start <= at
            && end.is_none_or(|until| at < until)
            && operator.replace(&slice.market_partner_id).is_some()
        {
            return Err("overlapping MaLo-ID operator assignments");
        }
    }
    operator.ok_or("missing MaLo-ID operator assignment")
}

fn matches_request(result: &MaloIdentResultPositive, params: &IdentificationParameter) -> bool {
    let location = &result.data_market_location;
    let address = &params.identification_parameter_address;
    if location.energy_direction != params.energy_direction
        || address
            .address
            .as_ref()
            .is_some_and(|a| Some(a) != location.data_market_location_address.as_ref())
        || address
            .name
            .as_ref()
            .is_some_and(|n| Some(n) != location.data_market_location_name.as_ref())
    {
        return false;
    }
    let Some(ids) = &params.identification_parameter_id else {
        return true;
    };
    let meters = result.data_meter_locations.as_deref().unwrap_or_default();
    let tranches = result.data_tranches.as_deref().unwrap_or_default();
    ids.customer_number.is_none()
        && ids
            .malo_id
            .as_ref()
            .is_none_or(|id| id == &location.malo_id)
        && ids.melo_ids.as_ref().is_none_or(|v| {
            !v.is_empty() && v.iter().all(|id| meters.iter().any(|m| &m.melo_id == id))
        })
        && ids.meter_numbers.as_ref().is_none_or(|v| {
            !v.is_empty()
                && v.iter()
                    .all(|id| meters.iter().any(|m| &m.meter_number == id))
        })
        && ids.tranchen_ids.as_ref().is_none_or(|v| {
            !v.is_empty()
                && v.iter()
                    .all(|id| tranches.iter().any(|t| &t.tranchen_id == id))
        })
}

fn malo_suffix(tenant_id: &str, malo_id: &str) -> String {
    // Sanitise malo_id: replace path-unsafe chars with `_` so the suffix cannot
    // escape the `mc/` namespace via e.g. `../../e/stream`.
    let safe_id = malo_id.replace(['/', '\\', '\0'], "_");
    format!("{tenant_id}/{safe_id}")
}

fn address_prefix(tenant: &str, address: &PostalAddress) -> Option<String> {
    use sha2::{Digest as _, Sha256};
    for field in [&address.zip_code, &address.city, &address.street] {
        if field.as_deref()?.trim().is_empty() {
            return None;
        }
    }
    address.house_number?;
    let digest = Sha256::digest(serde_json::to_vec(address).ok()?);
    Some(format!("{tenant}/{}/", hex::encode(digest)))
}

// ── Stats ─────────────────────────────────────────────────────────────────────

/// Per-tenant statistics returned by `GET /admin/malo/stats`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MaloCacheStats {
    pub tenant_id: String,
    pub count: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_upsert: Option<OffsetDateTime>,
}

// ── MaloIdentResolved / MaloIdentResultCache ──────────────────────────────────

/// Resolved MaLo-ID identification result — the correlation bridge for
/// `maloid.lieferbeginn.fortsetzen`.
///
/// Stored under key `mc_txres/{tenant_id}/{tx_id}` after a successful
/// positive MaLo-ID callback delivery. The ERP uses the `tx_id` it received
/// when calling `POST /maloId/request/v1` to look up the resolved `malo_id`
/// and `nb_mp_id` for the follow-on PID 55001 Lieferbeginn dispatch.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MaloIdentResolved {
    /// The `tx_id` from the original `POST /maloId/request/v1` request.
    pub tx_id: String,
    /// The resolved Marktlokations-ID (11-digit).
    pub malo_id: String,
    /// The NB's MP-ID (13-digit), resolved from the MaLo record at callback
    /// delivery time.
    pub nb_mp_id: String,
    /// Start of the delivery attempt sequence for the positive callback.
    #[serde(with = "time::serde::rfc3339")]
    pub resolved_at: OffsetDateTime,
}

/// Positive MaLo-ID continuations keyed by tenant and original request UUID.
#[derive(Clone)]
pub struct MaloIdentResultCache {
    store: SlateDbStore,
}

impl MaloIdentResultCache {
    /// Create a new result cache backed by the shared store.
    #[must_use]
    pub fn new(store: SlateDbStore) -> Self {
        Self { store }
    }

    /// Publish the ERP notice only with its matching continuation.
    #[must_use = "retry a failed publication"]
    pub(crate) async fn publish_result(
        &self,
        result: &MaloIdentResolved,
        notice: &mako_engine::outbox::OutboxMessage,
    ) -> Result<(), mako_engine::error::EngineError> {
        use mako_engine::error::EngineError;
        let suffix = txres_suffix(&notice.tenant_id.to_string(), &result.tx_id);
        let data = serde_json::to_vec(result).map_err(|e| EngineError::outbox(e.to_string()))?;
        if !self
            .store
            .enqueue_bound_once(MC_TXRES, &suffix, &data, notice)
            .await?
        {
            return Err(EngineError::outbox("conflicting MaLo-ID continuation"));
        }
        Ok(())
    }

    /// Look up the resolved result for a given `tx_id`.
    ///
    /// Returns `None` if the identification request has not yet completed
    /// (callback not yet delivered) or if the `tx_id` is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error on storage failure.
    pub async fn get_result(
        &self,
        tenant_id: &str,
        tx_id: &str,
    ) -> Result<Option<MaloIdentResolved>, anyhow::Error> {
        let suffix = txres_suffix(tenant_id, tx_id);
        match self.store.kv_get(MC_TXRES, &suffix).await? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }
}

/// Build the suffix (without `mc_txres/` prefix) for a tx-result key.
fn txres_suffix(tenant_id: &str, tx_id: &str) -> String {
    // Sanitise tx_id — replace path-unsafe chars with `_` so the suffix
    // does not escape the `mc_txres/` namespace.
    let safe_tx = tx_id.replace(['/', '\\', '\0'], "_");
    format!("{tenant_id}/{safe_tx}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn address_membership_tracks_moves_removals_and_concurrent_occupants() {
        let tenant = TenantId::new();
        let db = SlateDbStore::open_in_memory().await.unwrap();
        let cache = SlateDbMaloCache::new(db.clone(), tenant);
        let other = SlateDbMaloCache::new(db, TenantId::new());
        let tenant = tenant.to_string();
        let address = json!({"zipCode":"12345","city":"Berlin","street":"Markt","houseNumber":1});
        let params: IdentificationParameter = serde_json::from_value(json!({
            "identificationDateTime":"2026-09-30T22:00:00Z", "energyDirection":"consumption",
            "identificationParameterAddress":{"address":address},
        }))
        .unwrap();
        let record = |id: &str| {
            serde_json::from_value::<MaloIdentResultPositive>(json!({
            "dataMarketLocation":{
                "maloId":id, "energyDirection":"consumption",
                "measurementTechnologyClassification":"conventionalMeasuringSystem",
                "optionalChangeForecastBasis":"notPossible", "dataMarketLocationProperties":[],
                "dataMarketLocationNetworkOperators":[], "dataMarketLocationTransmissionSystemOperators":[],
                "dataMarketLocationAddress":address
            }
        })).unwrap()
        };
        let first = record("51238696012");
        let mut second = record("51238696781");
        let (a, b) = tokio::join!(cache.upsert(&first), cache.upsert(&second));
        a.unwrap();
        b.unwrap();
        other.upsert(&first).await.unwrap();
        assert!(other.lookup(&tenant, &params).await.unwrap().is_none());
        assert!(cache.lookup(&tenant, &params).await.unwrap().is_none());
        second
            .data_market_location
            .data_market_location_address
            .as_mut()
            .unwrap()
            .house_number_addition = Some("a".into());
        cache.upsert(&second).await.unwrap();
        assert_eq!(cache.stats().await.unwrap().count, 2);
        assert_eq!(
            cache.lookup(&tenant, &params).await.unwrap().as_ref(),
            Some(&first)
        );
        let mut changed = params.clone();
        changed.energy_direction = energy_api::models::electricity::EnergyDirection::Production;
        assert!(cache.lookup(&tenant, &changed).await.unwrap().is_none());
        assert!(cache.remove("51238696012").await.unwrap());
        assert!(!cache.remove("51238696012").await.unwrap());
        assert_eq!(cache.stats().await.unwrap().count, 1);
        assert!(cache.lookup(&tenant, &params).await.unwrap().is_none());
        assert_eq!(other.stats().await.unwrap().count, 1);
    }
}
