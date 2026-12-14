//! A bounded replay window for each authenticated endpoint. A lagging
//! consumer must resnapshot when its cursor precedes an evicted change.
use super::{AgentBook, Contract, Identity, Result, Status};
use std::collections::VecDeque;

pub const REPLAY_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Opened,
    Changed,
    Overdue,
    Resolved,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notification {
    pub kind: Kind,
    pub contract: Contract,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Changes {
    pub revision: u64,
    pub events: Vec<Notification>,
}

#[derive(Default)]
pub(super) struct Window {
    through: u64,
    events: VecDeque<Notification>,
}

impl Window {
    fn push(&mut self, kind: Kind, contract: &Contract) {
        if self.events.len() == REPLAY_LIMIT {
            self.through = self.events.pop_front().unwrap().contract.revision;
        }
        self.events.push_back(Notification {
            kind,
            contract: contract.clone(),
        });
    }
}

impl super::Tenant {
    /// Called only from the post-commit publication path and journal replay.
    pub(super) fn publish(&mut self, contract: &Contract) {
        let old_open = self
            .contracts
            .get(&contract.id)
            .is_some_and(Contract::is_open);
        let kind = match (old_open, contract.status) {
            (_, Status::Overdue) => Kind::Overdue,
            (false, Status::Mismatched) => Kind::Opened,
            (true, Status::Mismatched) => Kind::Changed,
            (true, Status::Resolved | Status::Withdrawn | Status::Settled) => Kind::Resolved,
            _ => return,
        };
        #[cfg(feature = "bench-internals")]
        {
            self.latest_notice = Some((
                contract.revision,
                contract.requester.clone(),
                contract.executor.clone(),
            ));
        }
        for agent in [&contract.requester, &contract.executor] {
            if self.disabled.contains(agent) {
                continue;
            }
            self.windows
                .entry(agent.clone())
                .or_default()
                .push(kind, contract);
        }
    }
}

impl AgentBook {
    /// Trusted single-writer benchmark only. Wake a multiplexed subscriber
    /// after a transition. The durable per-agent feed supplies the actual rows.
    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn bench_notice(&self, tenant: &str) -> Option<(u64, &str, &str)> {
        let (revision, owner, worker) = self.tenants.get(tenant)?.latest_notice.as_ref()?;
        Some((*revision, owner, worker))
    }

    pub fn revision(&self, who: &Identity) -> Result<u64> {
        Ok(self.authorized(who)?.revision)
    }

    /// Take a consistent batch strictly after this principal's saved revision.
    /// Save the returned revision only after applying every event.
    pub fn changes_since(&self, who: &Identity, after: u64) -> Result<Changes> {
        let state = self.authorized(who)?;
        if after > state.revision || state.resumed.get(who.agent()).is_some_and(|r| after < *r) {
            return Err("RESYNC");
        }
        let mut batch = Changes {
            revision: state.revision,
            events: Vec::new(),
        };
        if let Some(window) = state.windows.get(who.agent()) {
            if after < window.through {
                return Err("RESYNC");
            }
            batch.events.extend(
                window
                    .events
                    .iter()
                    .filter(|e| e.contract.revision > after)
                    .cloned(),
            );
        }
        Ok(batch)
    }
}
