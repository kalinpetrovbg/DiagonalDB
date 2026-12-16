//! Tenant-local registration and deterministic task contracts.
//! The network server binds identities to credentials. Like other embedded
//! APIs, callers here are trusted to provide the authenticated principal.
use crate::{Error, Options, Store, Tx, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod feed;
mod history;
pub use history::HistoryStats;
mod model;
pub mod resolution;
pub use feed::{Changes, Kind, Notification, REPLAY_LIMIT};
pub use model::{Action, Contract, Outcome, Reason, Status};
use model::{Event, Tenant};

const LOG: &str = "@agents-v1";

pub fn identifier(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn checked(s: &str) -> Result<&str> {
    identifier(s).then_some(s).ok_or("SYNTAX")
}

pub type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Identity {
    tenant: String,
    agent: String,
}

impl Identity {
    pub fn new(tenant: &str, agent: &str) -> Result<Self> {
        Ok(Self {
            tenant: checked(tenant)?.into(),
            agent: checked(agent)?.into(),
        })
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }
    pub fn agent(&self) -> &str {
        &self.agent
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub revision: u64,
    pub affected_peers: usize,
    pub contracts: Vec<Contract>,
}

pub struct AgentBook {
    db: Store,
    policies: bool,
    tenants: BTreeMap<String, Tenant>,
}

impl AgentBook {
    /// Rebuild the registry and contract views from synchronized, ordered events.
    pub fn open(root: impl AsRef<Path>) -> crate::Result<Self> {
        Self::open_namespace(root.as_ref().join("agents-v1"), false)
    }

    /// Opt in to a separate journal. A 1.0 reader cannot interpret policy events.
    pub fn open_policy_book(root: impl AsRef<Path>) -> crate::Result<Self> {
        Self::open_namespace(root.as_ref().join("agents-policies-v1"), true)
    }

    fn open_namespace(path: std::path::PathBuf, policies: bool) -> crate::Result<Self> {
        let db = Store::open_paired(path, Options::default())?;
        let mut book = Self {
            db,
            policies,
            tenants: BTreeMap::new(),
        };
        if let Some(log) = book.db.row(LOG) {
            for (key, value) in log.fields {
                if key == LOG {
                    continue;
                }
                let invalid = || Error::Corrupt("invalid agent event".into());
                let (tenant, seq) = key.split_once(':').ok_or_else(invalid)?;
                let text = value.as_str().ok_or_else(invalid)?;
                if !identifier(tenant) || book.db.get(&key, LOG)?.as_ref() != Some(&value) {
                    return Err(invalid());
                }
                let state = book.tenants.entry(tenant.into()).or_default();
                if seq != format!("{:020}", state.revision + 1) {
                    return Err(invalid());
                }
                let event = state.prepare(text).map_err(|_| invalid())?;
                state.install(event);
            }
        }
        Ok(book)
    }

    fn commit(&mut self, tenant: &str, text: &str) -> Result<u64> {
        let state = self.tenants.entry(tenant.into()).or_default();
        let event = state.prepare(text)?;
        let key = format!("{tenant}:{:020}", state.revision + 1);
        let mut tx = Tx::new();
        tx.set(LOG, &key, text).set(&key, LOG, text);
        if let Event::Edit { contract, .. } = &event {
            state.project(&mut tx, tenant, contract);
        }
        self.db.commit(tx).map_err(|_| "STORAGE")?;
        state.install(event);
        Ok(state.revision)
    }

    pub fn register(&mut self, who: &Identity) -> Result<u64> {
        if self
            .tenants
            .get(who.tenant())
            .is_some_and(|s| s.registry.contains_key(who.agent()))
        {
            return self.resolve(who, who.agent());
        }
        self.commit(&who.tenant, &format!("REGISTER {}", who.agent))
    }

    fn authorized(&self, who: &Identity) -> Result<&Tenant> {
        let state = self
            .tenants
            .get(&who.tenant)
            .filter(|s| s.registry.contains_key(&who.agent))
            .ok_or("UNREGISTERED")?;
        if state.disabled.contains(&who.agent) {
            return Err("ACCESS");
        }
        Ok(state)
    }

    pub fn resolve(&self, who: &Identity, name: &str) -> Result<u64> {
        self.authorized(who)?
            .registry
            .get(checked(name)?)
            .copied()
            .ok_or("NOT_FOUND")
    }

    pub fn contract(&self, who: &Identity, id: &str) -> Result<&Contract> {
        self.authorized(who)?.visible(&who.agent, checked(id)?)
    }

    /// The idempotency namespace is one reporter within one tenant.
    pub fn apply(&mut self, who: &Identity, key: &str, action: Action) -> Result<u64> {
        let state = self.authorized(who)?;
        match action {
            Action::Govern { .. } | Action::Attest { .. } | Action::Escalate { .. }
                if !self.policies =>
            {
                return Err("POLICY_BOOK_REQUIRED")
            }
            Action::Expect { .. } if self.policies => return Err("POLICY_REQUIRED"),
            _ => {}
        }
        let text = format!("EDIT {} {} {}", who.agent, checked(key)?, action);
        if let Some((saved, rev)) = state.keys.get(&(who.agent.clone(), key.to_owned())) {
            return if *saved == text {
                Ok(*rev)
            } else {
                Err("KEY_REUSE")
            };
        }
        // Reparse the canonical form to reject malformed identifiers constructed
        // through a public Rust enum as well as over the wire.
        if Action::from_journal(&text.split_ascii_whitespace().skip(3).collect::<Vec<_>>())
            .ok()
            .as_ref()
            != Some(&action)
        {
            return Err("SYNTAX");
        }
        self.commit(&who.tenant, &text)
    }

    /// The trusted scheduler supplies epoch seconds. A tick materializes each
    /// due pending contract once, in (deadline, ID) order.
    pub fn advance(&mut self, tenant: &str, now: u64) -> Result<()> {
        checked(tenant)?;
        while let Some((deadline, id)) = self.tenants.get(tenant).and_then(|t| t.deadlines.first())
        {
            if *deadline > now {
                break;
            }
            self.commit(tenant, &format!("DUE {id} {now}"))?;
        }
        Ok(())
    }

    pub fn seal(&self) -> crate::Result<()> {
        self.db.seal()
    }
    pub fn compact(&self) -> crate::Result<()> {
        self.db.compact()
    }
}

impl Tenant {
    // Separate the two axes that count distinct peers from those that count
    // individual open contracts. Only actionable differences enter the index.
    fn project(&self, tx: &mut Tx, tenant: &str, c: &Contract) {
        let node = format!("c:{tenant}:{}", c.id);
        let (a, b) = c.endpoints();
        let peers = (format!("p:{tenant}:{a}"), format!("p:{tenant}:{b}"));
        let n = self.pair_count(c);
        if n == 0 {
            tx.remove(&peers.0, &peers.1);
        } else {
            tx.set(&peers.0, &peers.1, n);
        }
        for agent in [&c.requester, &c.executor] {
            let name = format!("a:{tenant}:{agent}");
            if c.is_open() {
                let expected = c.expected.to_string();
                let reported = c
                    .reported
                    .as_ref()
                    .map_or_else(|| "MISSING".into(), ToString::to_string);
                let (own, other) = if *agent == c.requester {
                    (expected, reported)
                } else {
                    (reported, expected)
                };
                tx.set(&name, &node, own).set(&node, &name, other);
            } else {
                tx.remove(&name, &node).remove(&node, &name);
            }
        }
    }
}

impl AgentBook {
    /// An immutable borrow covers the revision, both diagonals and all reports.
    pub fn diagonal(&self, who: &Identity) -> Result<Snapshot> {
        let state = self.authorized(who)?;
        let axis = format!("a:{}:{}", who.tenant, who.agent);
        let peers = format!("p:{}:{}", who.tenant, who.agent);
        let mut contracts = Vec::new();
        let prefix = format!("c:{}:", who.tenant);
        for diff in self.db.diagonal(&axis).map_err(|_| "STORAGE")? {
            let id = diff.peer.strip_prefix(&prefix).ok_or("CORRUPT")?;
            let c = state.visible(&who.agent, id)?;
            let expected = Some(Value::Str(c.expected.to_string()));
            let reported = Some(Value::Str(
                c.reported
                    .as_ref()
                    .map_or_else(|| "MISSING".into(), ToString::to_string),
            ));
            let (own, other) = if c.requester == who.agent {
                (expected, reported)
            } else {
                (reported, expected)
            };
            if !c.is_open() || diff.values.forward != own || diff.values.reverse != other {
                return Err("CORRUPT");
            }
            contracts.push(c.clone());
        }
        let count = |name: &str| match self.db.get(name, name).map_err(|_| "STORAGE")? {
            Some(Value::Int(n)) => usize::try_from(n).map_err(|_| "CORRUPT"),
            None => Ok(0),
            _ => Err("CORRUPT"),
        };
        if count(&axis)? != contracts.len() {
            return Err("CORRUPT");
        }
        Ok(Snapshot {
            revision: state.revision,
            affected_peers: count(&peers)?,
            contracts,
        })
    }

    /// Benchmark-only duplicate of the diagonal read with stage clocks.
    /// Compare its result with the uninstrumented path; timing is diagnostic.
    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn bench_diagonal_stages(&self, who: &Identity) -> Result<(Snapshot, [u128; 4])> {
        let t = std::time::Instant::now();
        let state = self.authorized(who)?;
        let axis = format!("a:{}:{}", who.tenant, who.agent);
        let peers = format!("p:{}:{}", who.tenant, who.agent);
        let mut contracts = Vec::new();
        let prefix = format!("c:{}:", who.tenant);
        let setup = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let differences = self.db.diagonal(&axis).map_err(|_| "STORAGE")?;
        let index = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        for diff in differences {
            let id = diff.peer.strip_prefix(&prefix).ok_or("CORRUPT")?;
            let c = state.visible(&who.agent, id)?;
            let expected = Some(Value::Str(c.expected.to_string()));
            let reported = Some(Value::Str(
                c.reported
                    .as_ref()
                    .map_or_else(|| "MISSING".into(), ToString::to_string),
            ));
            let (own, other) = if c.requester == who.agent {
                (expected, reported)
            } else {
                (reported, expected)
            };
            if !c.is_open() || diff.values.forward != own || diff.values.reverse != other {
                return Err("CORRUPT");
            }
            contracts.push(c.clone());
        }
        let materialize = t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        let count = |name: &str| match self.db.get(name, name).map_err(|_| "STORAGE")? {
            Some(Value::Int(n)) => usize::try_from(n).map_err(|_| "CORRUPT"),
            None => Ok(0),
            _ => Err("CORRUPT"),
        };
        if count(&axis)? != contracts.len() {
            return Err("CORRUPT");
        }
        let view = Snapshot {
            revision: state.revision,
            affected_peers: count(&peers)?,
            contracts,
        };
        Ok((view, [setup, index, materialize, t.elapsed().as_nanos()]))
    }

    /// Benchmark-only count projection: avoid materializing contract bodies.
    /// The caller holds an immutable book borrow across both diagonal reads.
    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn bench_counts(&self, who: &Identity) -> Result<(u64, usize, usize)> {
        let state = self.authorized(who)?;
        let axis = format!("a:{}:{}", who.tenant, who.agent);
        let peers = format!("p:{}:{}", who.tenant, who.agent);
        let count = |name: &str| match self.db.get(name, name).map_err(|_| "STORAGE")? {
            Some(Value::Int(n)) => usize::try_from(n).map_err(|_| "CORRUPT"),
            None => Ok(0),
            _ => Err("CORRUPT"),
        };
        Ok((state.revision, count(&axis)?, count(&peers)?))
    }

    /// Check the native index and both counts against a full contract walk.
    pub fn verify(&self, who: &Identity) -> Result<Snapshot> {
        let state = self.authorized(who)?;
        let view = self.diagonal(who)?;
        let mut expected = Vec::new();
        let mut counts = BTreeMap::<String, i64>::new();
        for c in state.contracts.values() {
            if let Some(peer) = c.peer(&who.agent) {
                let differs = match &c.reported {
                    Some(v) => *v != c.expected,
                    None => c.status == Status::Overdue,
                };
                let settled = c.review.as_ref().is_some_and(|r| r.accepted.is_some());
                if settled != (c.status == Status::Settled) {
                    return Err("CORRUPT");
                }
                if differs && !settled && c.status != Status::Withdrawn {
                    expected.push(c.clone());
                    *counts
                        .entry(format!("p:{}:{peer}", who.tenant))
                        .or_default() += 1;
                }
            }
        }
        if view.contracts != expected || view.affected_peers != counts.len() {
            return Err("CORRUPT");
        }
        let actor = format!("a:{}:{}", who.tenant, who.agent);
        let peers = format!("p:{}:{}", who.tenant, who.agent);
        self.db.verify_diagonal(&actor).map_err(|_| "CORRUPT")?;
        for diff in self.db.verify_diagonal(&peers).map_err(|_| "CORRUPT")? {
            let n = counts.remove(&diff.peer).ok_or("CORRUPT")?;
            let (a, b) = if peers < diff.peer {
                (Some(Value::Int(n)), None)
            } else {
                (None, Some(Value::Int(n)))
            };
            if diff.values.forward != a || diff.values.reverse != b {
                return Err("CORRUPT");
            }
        }
        if !counts.is_empty() {
            return Err("CORRUPT");
        }
        Ok(view)
    }
}
