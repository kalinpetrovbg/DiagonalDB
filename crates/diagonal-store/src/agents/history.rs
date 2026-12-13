//! Historical snapshots reuse the committed journal. Cold reads replay
//! the tenant prefix without keeping another unbounded version index.
use super::{AgentBook, Contract, Identity, Result, Snapshot, Tenant, LOG};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryStats {
    pub registrations: usize,
    pub contracts: usize,
    pub open_contracts: usize,
    pub retained_revisions: u64,
    pub event_payload_bytes: usize,
}

impl AgentBook {
    /// Trusted benchmark audit only. Compare the original commands after
    /// process death, including events with no remaining open contract.
    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn bench_record(&self, tenant: &str, revision: u64) -> Result<String> {
        super::checked(tenant)?;
        let key = format!("{tenant}:{revision:020}");
        self.db
            .get(LOG, &key)
            .map_err(|_| "STORAGE")?
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or("NOT_FOUND")
    }

    /// Trusted operator interface. The supplied set is authoritative for
    /// the entire book. Each changed grant becomes one synchronized event.
    pub fn reconcile_access<'a>(
        &mut self,
        enabled: impl IntoIterator<Item = &'a Identity>,
    ) -> Result<()> {
        let enabled: BTreeSet<_> = enabled.into_iter().collect();
        let mut edits = Vec::new();
        for (tenant, state) in &self.tenants {
            for name in state.registry.keys() {
                let who = Identity::new(tenant, name)?;
                let grant = enabled.contains(&who);
                if grant == state.disabled.contains(name) {
                    let flag = if grant { "ON" } else { "OFF" };
                    edits.push((tenant.clone(), format!("ACCESS {name} {flag}")));
                }
            }
        }
        for (tenant, action) in edits {
            self.commit(&tenant, &action)?;
        }
        Ok(())
    }

    fn past(&self, tenant: &str, through: u64) -> Result<Tenant> {
        let latest = self.tenants.get(tenant).ok_or("NOT_FOUND")?;
        if through > latest.revision {
            return Err("REVISION");
        }
        let mut state = Tenant::default();
        for revision in 1..=through {
            let key = format!("{tenant}:{revision:020}");
            let record = self
                .db
                .get(LOG, &key)
                .map_err(|_| "STORAGE")?
                .ok_or("CORRUPT")?;
            let text = record.as_str().ok_or("CORRUPT")?;
            state.install(state.prepare(text).map_err(|_| "CORRUPT")?);
        }
        Ok(state)
    }

    /// Trusted audit view. None means the principal was not registered yet.
    pub fn access_at(&self, who: &Identity, through: u64) -> Result<Option<bool>> {
        let state = self.past(who.tenant(), through)?;
        Ok(state
            .registry
            .contains_key(who.agent())
            .then(|| !state.disabled.contains(who.agent())))
    }

    fn permitted_at(&self, who: &Identity, through: u64) -> Result<Tenant> {
        self.authorized(who)?;
        let state = self.past(who.tenant(), through)?;
        if state.disabled.contains(who.agent()) || !state.registry.contains_key(who.agent()) {
            return Err("ACCESS");
        }
        Ok(state)
    }

    pub fn contract_at(&self, who: &Identity, id: &str, through: u64) -> Result<Contract> {
        self.permitted_at(who, through)?
            .visible(who.agent(), super::checked(id)?)
            .cloned()
    }

    pub fn at(&self, who: &Identity, through: u64) -> Result<Snapshot> {
        let state = self.permitted_at(who, through)?;
        let contracts: Vec<_> = state
            .contracts
            .into_values()
            .filter(|c| c.is_open() && c.peer(who.agent()).is_some())
            .collect();
        let affected_peers = contracts
            .iter()
            .filter_map(|c| c.peer(who.agent()))
            .collect::<BTreeSet<_>>()
            .len();
        Ok(Snapshot {
            revision: through,
            affected_peers,
            contracts,
        })
    }

    /// Count one logical payload per retained event. Physical storage
    /// also includes the mirror, names, live projections and indexes.
    pub fn history_stats(&self, tenant: &str) -> Result<HistoryStats> {
        let state = self.tenants.get(tenant).ok_or("NOT_FOUND")?;
        let mut bytes = 0;
        for revision in 1..=state.revision {
            let key = format!("{tenant}:{revision:020}");
            bytes += self
                .db
                .get(LOG, &key)
                .map_err(|_| "STORAGE")?
                .and_then(|v| v.as_str().map(str::len))
                .ok_or("CORRUPT")?;
        }
        Ok(HistoryStats {
            registrations: state.registry.len(),
            contracts: state.contracts.len(),
            open_contracts: state.contracts.values().filter(|c| c.is_open()).count(),
            retained_revisions: state.revision,
            event_payload_bytes: bytes,
        })
    }
}
