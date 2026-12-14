//! Version 1 dispute policy for embedded books. The host authenticates the
//! principals, verifies external records and provisions policies before reports.
use super::{checked, AgentBook, Contract, Identity, Outcome, Reason, Result, Status, Tenant};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The named reviewer is independent of the endpoints and automated sources.
/// An empty configuration with a reviewer requires human review.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub reviewer: String,
    pub require_human: bool,
    pub tolerance: Option<u64>,
    pub authority: Option<String>,
    pub verifier: Option<String>,
    pub voters: BTreeSet<String>,
    pub allow_consensus: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewReason {
    Required,
    UnusableReport,
    NoAutomaticRule,
    Deadlock,
    Escalated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Manual(ReviewReason),
    Tolerance,
    Authority,
    Evidence,
    Quorum,
    Consensus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub value: Outcome,
    pub reference: String,
    pub revision: u64,
}

/// The statements remain separate from both sides of the original contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub policy: Policy,
    pub initial: Option<Method>,
    pub method: Option<Method>,
    pub statements: BTreeMap<String, Statement>,
    pub escalation: Option<(String, String, u64)>,
    pub accepted: Option<Outcome>,
}

impl Policy {
    pub(super) fn validate(&self, tenant: &Tenant, c: &Contract) -> Result<()> {
        if self.tolerance.is_some() && !matches!(c.expected, Outcome::Integer(_))
            || !self.voters.is_empty() && !(3..=31).contains(&self.voters.len())
        {
            return Err("POLICY");
        }
        let mut names = BTreeSet::new();
        for name in std::iter::once(&self.reviewer)
            .chain(&self.authority)
            .chain(&self.verifier)
            .chain(&self.voters)
        {
            if !names.insert(name)
                || c.peer(name).is_some()
                || !tenant.registry.contains_key(name)
                || tenant.disabled.contains(name)
            {
                return Err("POLICY");
            }
        }
        Ok(())
    }

    // Ordered by the policy agreed at creation, never by which inputs arrived.
    fn select(&self, c: &Contract) -> Method {
        if self.require_human {
            return Method::Manual(ReviewReason::Required);
        }
        if c.reason() != Some(Reason::Value) {
            return Method::Manual(ReviewReason::UnusableReport);
        }
        if let (Some(limit), Outcome::Integer(a), Some(Outcome::Integer(b))) =
            (self.tolerance, &c.expected, &c.reported)
        {
            if a.abs_diff(*b) <= limit {
                return Method::Tolerance;
            }
        }
        if self.authority.is_some() {
            Method::Authority
        } else if self.verifier.is_some() {
            Method::Evidence
        } else if !self.voters.is_empty() {
            Method::Quorum
        } else if self.allow_consensus {
            Method::Consensus
        } else {
            Method::Manual(ReviewReason::NoAutomaticRule)
        }
    }

    pub(super) fn parse(fields: &[&str]) -> Result<Self> {
        let [reviewer, human, tolerance, authority, verifier, consensus, voters @ ..] = fields
        else {
            return Err("SYNTAX");
        };
        let optional = |s: &str| {
            if s == "~" {
                Ok(None)
            } else {
                checked(s).map(|v| Some(v.to_owned()))
            }
        };
        let policy = Self {
            reviewer: checked(reviewer)?.into(),
            require_human: human.parse().map_err(|_| "SYNTAX")?,
            tolerance: if *tolerance == "~" {
                None
            } else {
                Some(tolerance.parse().map_err(|_| "SYNTAX")?)
            },
            authority: optional(authority)?,
            verifier: optional(verifier)?,
            voters: voters
                .iter()
                .map(|name| checked(name).map(str::to_owned))
                .collect::<Result<_>>()?,
            allow_consensus: consensus.parse().map_err(|_| "SYNTAX")?,
        };
        if policy.voters.len() != voters.len() {
            return Err("POLICY");
        }
        Ok(policy)
    }
}

impl fmt::Display for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} {} {} {} {}",
            self.reviewer,
            self.require_human,
            self.tolerance.map_or_else(|| "~".into(), |n| n.to_string()),
            self.authority.as_deref().unwrap_or("~"),
            self.verifier.as_deref().unwrap_or("~"),
            self.allow_consensus
        )?;
        for name in &self.voters {
            write!(f, " {name}")?;
        }
        Ok(())
    }
}

impl Review {
    pub(super) fn new(policy: Policy) -> Self {
        Self {
            policy,
            initial: None,
            method: None,
            statements: BTreeMap::new(),
            escalation: None,
            accepted: None,
        }
    }

    fn eligible(&self, actor: &str, endpoint: bool) -> bool {
        match self.method {
            Some(Method::Authority) => self.policy.authority.as_deref() == Some(actor),
            Some(Method::Evidence) => self.policy.verifier.as_deref() == Some(actor),
            Some(Method::Quorum) => self.policy.voters.contains(actor),
            Some(Method::Consensus) => endpoint,
            Some(Method::Manual(_)) => self.policy.reviewer == actor,
            _ => false,
        }
    }

    fn record(&mut self, actor: &str, statement: Statement) -> Result<()> {
        if self.statements.contains_key(actor) {
            return Err("ALREADY_VOTED");
        }
        let value = statement.value.clone();
        self.statements.insert(actor.into(), statement);
        let electorate = match self.method {
            Some(Method::Quorum) => self.policy.voters.len(),
            Some(Method::Consensus) => 2,
            _ => 1,
        };
        let needed = electorate / 2 + 1;
        let support = self
            .statements
            .values()
            .filter(|s| s.value == value)
            .count();
        if support >= needed {
            self.accepted = Some(value);
        } else if self.statements.len() == electorate {
            self.method = Some(Method::Manual(ReviewReason::Deadlock));
        }
        Ok(())
    }
}

impl Contract {
    pub(super) fn start_review(&mut self) {
        if let Some(mut review) = self.review.take() {
            let method = review.policy.select(self);
            review.initial = Some(method);
            review.method = Some(method);
            if method == Method::Tolerance {
                review.accepted = self.reported.clone();
                self.status = Status::Settled;
            }
            self.review = Some(review);
        }
    }
}

impl Tenant {
    pub(super) fn decide(
        &self,
        actor: &str,
        id: &str,
        version: u64,
        value: Option<Outcome>,
        reference: String,
    ) -> Result<Contract> {
        let original = self.contracts.get(id).ok_or("NOT_FOUND")?;
        let endpoint = original.peer(actor).is_some();
        let mut c = original.clone();
        let review = c.review.as_mut().ok_or("NOT_FOUND")?;
        let reviewer = review.policy.reviewer == actor;
        if !(endpoint || reviewer || review.eligible(actor, endpoint)) {
            return Err("NOT_FOUND");
        }
        if c.revision != version {
            return Err("STALE");
        }
        if c.status != Status::Mismatched {
            return Err("NO_DISPUTE");
        }
        c.revision = self.revision + 1;
        if let Some(value) = value {
            if !review.eligible(actor, endpoint) {
                return Err("ACCESS");
            }
            if matches!(value, Outcome::Failed | Outcome::Unknown)
                || std::mem::discriminant(&value) != std::mem::discriminant(&c.expected)
            {
                return Err("INVALID_DECISION");
            }
            // The host verifies the artifact. Pin its SHA-256 identity for audit.
            if review.method == Some(Method::Evidence)
                && (reference.len() != 64 || !reference.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err("EVIDENCE_DIGEST");
            }
            review.record(
                actor,
                Statement {
                    value,
                    reference,
                    revision: c.revision,
                },
            )?;
            if review.accepted.is_some() {
                c.status = Status::Settled;
            }
        } else {
            if !(endpoint || reviewer) || matches!(review.method, Some(Method::Manual(_))) {
                return Err("ACCESS");
            }
            review.escalation = Some((actor.into(), reference, c.revision));
            review.method = Some(Method::Manual(ReviewReason::Escalated));
        }
        Ok(c)
    }
}

impl AgentBook {
    /// An eligible participant can refresh a stale request without seeing
    /// another participant's vote, or the endpoints' private contract.
    pub fn review_request(&self, who: &Identity, id: &str) -> Result<(u64, Method)> {
        let c = self
            .authorized(who)?
            .contracts
            .get(checked(id)?)
            .ok_or("NOT_FOUND")?;
        let review = c.review.as_ref().ok_or("NOT_FOUND")?;
        if c.status != Status::Mismatched
            || !review.eligible(who.agent(), c.peer(who.agent()).is_some())
            || review.statements.contains_key(who.agent())
        {
            return Err("NOT_FOUND");
        }
        Ok((c.revision, review.method.ok_or("NOT_FOUND")?))
    }
}
