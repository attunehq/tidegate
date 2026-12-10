//! Per-replica verified cache of immutable API key metadata and tenant configuration snapshots
//! (`tenants.last_change`, meters, price schedules, budgets, alerts, and `due_marks`).
//!
//! Nothing cached here is trusted on its own: every statement that uses a cached key or tenant
//! snapshot re-asserts the backing rows in Postgres inside the same SQL statement (`api_keys`
//! existence/key-share lock, `tenants.last_change`, `budgets.due_marks`, and live `budgets`
//! status/limit and `spend`). A mismatch aborts or signals staleness and falls back to a fresh
//! read from Postgres, so a stale entry can never grant past a budget, honor a revoked key, or
//! misprice a reservation.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use tidegate_domain::access::UsedKey;
use tidegate_domain::ids::{BudgetId, KeyHash, MeterId, TenantId};
use tidegate_domain::model::BudgetStatus;
use tidegate_domain::num::Timestamp;

use crate::defaults::defaults_generation;
use crate::ledger::{KEY_USE_EVERY, Schedules, Stated};

/// Maximum API keys cached per replica (~800 KiB worst case).
const MAX_KEYS: usize = 4_096;

/// Maximum tenant snapshots cached per replica (~10 MiB worst case).
const MAX_TENANTS: usize = 1_024;

/// A cached API key's immutable identity and its last recorded `last_used_at` timestamp.
#[derive(Debug)]
pub(crate) struct CachedKey {
    /// The key's immutable id, role, app, and environment.
    pub(crate) used: UsedKey,
    /// Last `last_used_at` epoch ms known written to Postgres (`i64::MIN` if unknown).
    last_used_at: AtomicI64,
}

impl CachedKey {
    /// Creates a cached key entry with its last known `last_used_at` timestamp from Postgres.
    pub(crate) fn new(used: UsedKey, last_used_at: Option<i64>) -> Self {
        Self {
            used,
            last_used_at: AtomicI64::new(last_used_at.unwrap_or(i64::MIN)),
        }
    }

    /// Whether `api_keys.last_used_at` is due its once-a-minute update at `now`.
    pub(crate) fn needs_touch(&self, now: Timestamp) -> bool {
        let prev = self.last_used_at.load(Ordering::Relaxed);
        prev == i64::MIN || now.get().saturating_sub(prev) >= KEY_USE_EVERY
    }

    /// Records that Postgres now holds at least `at` for `last_used_at`.
    pub(crate) fn record_touch(&self, at: i64) {
        self.last_used_at.fetch_max(at, Ordering::Relaxed);
    }
}

/// One budget in a [`CachedTenant`], with its `due_marks` counter for detecting deployment
/// list-price updates (`write_defaults`).
#[derive(Clone, Debug)]
pub(crate) struct CachedBudget {
    /// The budget and its alerts.
    pub(crate) stated: Stated,
    /// `budgets.due_marks` as read in the snapshot.
    pub(crate) due_marks: i64,
}

/// A tenant's configuration snapshot as of `last_change`.
#[derive(Debug)]
pub(crate) struct CachedTenant {
    /// `tenants.last_change` when this snapshot was read.
    pub(crate) last_change: i64,
    /// In-process [`defaults_generation`] when this snapshot was read.
    defaults_gen: u64,
    /// Every meter defined by the tenant.
    pub(crate) meters: BTreeSet<MeterId>,
    /// Effective price schedules for every meter in the tenant.
    pub(crate) schedules: Schedules,
    /// Domain [`tidegate_domain::rules::prices::Schedules`] built once for spend reporting.
    pub(crate) spend_schedules: tidegate_domain::rules::prices::Schedules,
    /// Every budget of the tenant (archived included), sorted by `id` bytewise.
    pub(crate) budgets: Vec<CachedBudget>,
    /// For each meter, indices into `budgets` of non-archived budgets counting that meter, in
    /// `budget.id` bytewise order.
    pub(crate) active_by_meter: HashMap<MeterId, Vec<usize>>,
    /// Index into `budgets` by budget id.
    pub(crate) budget_index: HashMap<BudgetId, usize>,
}

impl CachedTenant {
    /// Builds an indexed snapshot from decoded rows (where `budgets` is sorted by `id` bytewise).
    pub(crate) fn new(
        last_change: i64,
        defaults_gen: u64,
        meters: BTreeSet<MeterId>,
        schedules: Schedules,
        budgets: Vec<CachedBudget>,
    ) -> Self {
        let mut active_by_meter: HashMap<MeterId, Vec<usize>> = HashMap::new();
        let mut budget_index = HashMap::with_capacity(budgets.len());
        for (index, cached) in budgets.iter().enumerate() {
            let definition = &cached.stated.budget.definition;
            budget_index.insert(definition.id.clone(), index);
            if cached.stated.budget.status != BudgetStatus::Archived {
                for meter in definition.meters.ids() {
                    active_by_meter
                        .entry(meter.clone())
                        .or_default()
                        .push(index);
                }
            }
        }
        let spend_schedules = tidegate_domain::rules::prices::Schedules::new(
            schedules
                .values()
                .flat_map(|schedule| schedule.as_slice().iter().cloned())
                .collect(),
        );
        Self {
            last_change,
            defaults_gen,
            meters,
            schedules,
            spend_schedules,
            budgets,
            active_by_meter,
            budget_index,
        }
    }
}

/// Bounded per-replica cache shared across [`crate::tenants::Tenants`] clones.
#[derive(Debug, Default)]
pub(crate) struct TenantCache {
    keys: RwLock<KeyStore>,
    tenants: RwLock<HashMap<TenantId, Arc<CachedTenant>>>,
}

/// Cached API keys grouped by tenant so lookups borrow `&str` with no allocation and tenant-wide
/// eviction is O(1).
#[derive(Debug, Default)]
struct KeyStore {
    by_tenant: HashMap<TenantId, HashMap<KeyHash, Arc<CachedKey>>>,
    total: usize,
}

impl TenantCache {
    /// Looks up a cached API key by tenant and hash.
    pub(crate) fn get_key(&self, tenant: &TenantId, hash: &KeyHash) -> Option<Arc<CachedKey>> {
        let store = self.keys.read().unwrap_or_else(PoisonError::into_inner);
        store
            .by_tenant
            .get(tenant.as_str())
            .and_then(|keys| keys.get(hash.as_str()))
            .map(Arc::clone)
    }

    /// Inserts or refreshes a cached API key.
    pub(crate) fn put_key(
        &self,
        tenant: &TenantId,
        hash: &KeyHash,
        used: UsedKey,
        last_used_at: Option<i64>,
    ) {
        let mut store = self.keys.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = store
            .by_tenant
            .get(tenant.as_str())
            .and_then(|keys| keys.get(hash.as_str()))
            && existing.used == used
        {
            if let Some(at) = last_used_at {
                existing.record_touch(at);
            }
            return;
        }
        if store.total >= MAX_KEYS {
            store.by_tenant.clear();
            store.total = 0;
        }
        let tenant_keys = store.by_tenant.entry(tenant.clone()).or_default();
        if tenant_keys
            .insert(hash.clone(), Arc::new(CachedKey::new(used, last_used_at)))
            .is_none()
        {
            store.total += 1;
        }
    }

    /// Evicts one API key (for example after a write finds it revoked).
    pub(crate) fn evict_key(&self, tenant: &TenantId, hash: &KeyHash) {
        let mut store = self.keys.write().unwrap_or_else(PoisonError::into_inner);
        let (removed, empty) = match store.by_tenant.get_mut(tenant.as_str()) {
            Some(tenant_keys) => (
                tenant_keys.remove(hash.as_str()).is_some(),
                tenant_keys.is_empty(),
            ),
            None => (false, false),
        };
        if removed {
            store.total = store.total.saturating_sub(1);
        }
        if empty {
            store.by_tenant.remove(tenant.as_str());
        }
    }

    /// Evicts every cached API key belonging to `tenant` (on key revocation).
    pub(crate) fn evict_tenant_keys(&self, tenant: &TenantId) {
        let mut store = self.keys.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(removed) = store.by_tenant.remove(tenant.as_str()) {
            store.total = store.total.saturating_sub(removed.len());
        }
    }

    /// Looks up a cached tenant configuration snapshot.
    pub(crate) fn get_tenant(&self, tenant: &TenantId) -> Option<Arc<CachedTenant>> {
        let generation = defaults_generation();
        let map = self.tenants.read().unwrap_or_else(PoisonError::into_inner);
        map.get(tenant.as_str())
            .filter(|cached| cached.defaults_gen == generation)
            .map(Arc::clone)
    }

    /// Inserts or replaces a tenant's configuration snapshot if it is at least as new as any
    /// cached one (by `last_change` and `defaults_gen`).
    pub(crate) fn put_tenant(&self, tenant: &TenantId, snapshot: Arc<CachedTenant>) {
        let mut map = self.tenants.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = map.get(tenant.as_str())
            && existing.defaults_gen == snapshot.defaults_gen
            && existing.last_change > snapshot.last_change
        {
            return;
        }
        if map.len() >= MAX_TENANTS && !map.contains_key(tenant.as_str()) {
            map.clear();
        }
        map.insert(tenant.clone(), snapshot);
    }

    /// Evicts a tenant's cached snapshot (after a local config change or staleness detection).
    pub(crate) fn invalidate_tenant(&self, tenant: &TenantId) {
        let mut map = self.tenants.write().unwrap_or_else(PoisonError::into_inner);
        map.remove(tenant.as_str());
    }
}
