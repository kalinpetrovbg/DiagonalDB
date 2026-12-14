use super::resolution::{Policy, Review};
use super::{checked, BTreeMap, BTreeSet, Result};
use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Integer(i64),
    Code(String),
    Null,
    Unknown,
    Failed,
}

impl Outcome {
    fn parse(s: &str) -> Result<Self> {
        match s {
            "NULL" => Ok(Self::Null),
            "UNKNOWN" => Ok(Self::Unknown),
            "FAILED" => Ok(Self::Failed),
            _ => match s.split_once(':') {
                Some(("i", n)) => Ok(Self::Integer(n.parse().map_err(|_| "SYNTAX")?)),
                Some(("s", code)) => Ok(Self::Code(checked(code)?.to_owned())),
                _ => Err("SYNTAX"),
            },
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(n) => write!(f, "i:{n}"),
            Self::Code(c) => write!(f, "s:{c}"),
            Self::Null => f.write_str("NULL"),
            Self::Unknown => f.write_str("UNKNOWN"),
            Self::Failed => f.write_str("FAILED"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Trusted host operation that pins a policy before the first report.
    Govern {
        id: String,
        executor: String,
        expected: Outcome,
        deadline: Option<u64>,
        policy: Box<Policy>,
    },
    Attest {
        id: String,
        version: u64,
        value: Outcome,
        reference: String,
    },
    Escalate {
        id: String,
        version: u64,
        reference: String,
    },
    Expect {
        id: String,
        executor: String,
        expected: Outcome,
        deadline: Option<u64>,
    },
    Report {
        id: String,
        outcome: Outcome,
    },
    Correct {
        id: String,
        version: u64,
        outcome: Outcome,
    },
    Withdraw {
        id: String,
    },
}

impl TryFrom<&[&str]> for Action {
    type Error = &'static str;
    fn try_from(parts: &[&str]) -> Result<Self> {
        match parts {
            ["EXPECT", id, executor, expected, deadline, "exact-v1"] => {
                let expected = Outcome::parse(expected)?;
                if matches!(expected, Outcome::Unknown | Outcome::Failed) {
                    return Err("SYNTAX");
                }
                Ok(Self::Expect {
                    id: checked(id)?.into(),
                    executor: checked(executor)?.into(),
                    expected,
                    deadline: if *deadline == "-" {
                        None
                    } else {
                        Some(deadline.parse().map_err(|_| "SYNTAX")?)
                    },
                })
            }
            ["REPORT", id, value] => Ok(Self::Report {
                id: checked(id)?.into(),
                outcome: Outcome::parse(value)?,
            }),
            ["CORRECT", id, version, value] => Ok(Self::Correct {
                id: checked(id)?.into(),
                version: version.parse().map_err(|_| "SYNTAX")?,
                outcome: Outcome::parse(value)?,
            }),
            ["WITHDRAW", id] => Ok(Self::Withdraw {
                id: checked(id)?.into(),
            }),
            _ => Err("SYNTAX"),
        }
    }
}

impl Action {
    // Additional journal verbs never enter the 1.0 TCP parser.
    pub(super) fn from_journal(parts: &[&str]) -> Result<Self> {
        match parts {
            ["GOVERN1", id, executor, expected, deadline, fields @ ..] => {
                let expected = Outcome::parse(expected)?;
                if matches!(expected, Outcome::Unknown | Outcome::Failed) {
                    return Err("SYNTAX");
                }
                Ok(Self::Govern {
                    id: checked(id)?.into(),
                    executor: checked(executor)?.into(),
                    expected,
                    deadline: if *deadline == "-" {
                        None
                    } else {
                        Some(deadline.parse().map_err(|_| "SYNTAX")?)
                    },
                    policy: Box::new(Policy::parse(fields)?),
                })
            }
            ["ATTEST1", id, version, value, reference] => Ok(Self::Attest {
                id: checked(id)?.into(),
                version: version.parse().map_err(|_| "SYNTAX")?,
                value: Outcome::parse(value)?,
                reference: checked(reference)?.into(),
            }),
            ["ESCALATE1", id, version, reference] => Ok(Self::Escalate {
                id: checked(id)?.into(),
                version: version.parse().map_err(|_| "SYNTAX")?,
                reference: checked(reference)?.into(),
            }),
            _ => Self::try_from(parts),
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Govern {
                id,
                executor,
                expected,
                deadline,
                policy,
            } => {
                let time = deadline.map_or_else(|| "-".to_owned(), |d| d.to_string());
                write!(f, "GOVERN1 {id} {executor} {expected} {time} {policy}")
            }
            Self::Attest {
                id,
                version,
                value,
                reference,
            } => write!(f, "ATTEST1 {id} {version} {value} {reference}"),
            Self::Escalate {
                id,
                version,
                reference,
            } => write!(f, "ESCALATE1 {id} {version} {reference}"),
            Self::Expect {
                id,
                executor,
                expected,
                deadline,
            } => {
                let time = deadline.map_or_else(|| "-".to_owned(), |d| d.to_string());
                write!(f, "EXPECT {id} {executor} {expected} {time} exact-v1")
            }
            Self::Report { id, outcome } => write!(f, "REPORT {id} {outcome}"),
            Self::Correct {
                id,
                version,
                outcome,
            } => write!(f, "CORRECT {id} {version} {outcome}"),
            Self::Withdraw { id } => write!(f, "WITHDRAW {id}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    Failed,
    Unknown,
    Type,
    Value,
    Deadline,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Pending,
    Resolved,
    Mismatched,
    Overdue,
    Withdrawn,
    Settled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Contract {
    pub id: String,
    pub requester: String,
    pub executor: String,
    pub expected: Outcome,
    pub reported: Option<Outcome>,
    pub deadline: Option<u64>,
    pub revision: u64,
    pub status: Status,
    pub review: Option<Box<Review>>,
}

impl Contract {
    pub fn reason(&self) -> Option<Reason> {
        match self.status {
            Status::Overdue => Some(Reason::Deadline),
            Status::Mismatched => Some(match self.reported.as_ref()? {
                Outcome::Failed => Reason::Failed,
                Outcome::Unknown => Reason::Unknown,
                value
                    if std::mem::discriminant(value) != std::mem::discriminant(&self.expected) =>
                {
                    Reason::Type
                }
                _ => Reason::Value,
            }),
            _ => None,
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self.status, Status::Mismatched | Status::Overdue)
    }

    pub fn peer(&self, agent: &str) -> Option<&str> {
        if agent == self.requester {
            Some(&self.executor)
        } else if agent == self.executor {
            Some(&self.requester)
        } else {
            None
        }
    }

    pub(super) fn endpoints(&self) -> (String, String) {
        let (a, b) = (&self.requester, &self.executor);
        (a.min(b).clone(), a.max(b).clone())
    }
}

// Edits dominate this transient enum. Keep the contract inline to avoid an
// extra allocation on every commit and replay of legacy books.
#[allow(clippy::large_enum_variant)]
pub(super) enum Event {
    Register(String),
    Access(String, bool),
    Edit {
        contract: Contract,
        retry: Option<(String, String, String)>,
    },
}

#[derive(Default)]
pub(super) struct Tenant {
    pub revision: u64,
    #[cfg(feature = "bench-internals")]
    pub(super) latest_notice: Option<(u64, String, String)>,
    pub(super) windows: BTreeMap<String, super::feed::Window>,
    pub disabled: BTreeSet<String>,
    pub resumed: BTreeMap<String, u64>,
    pub registry: BTreeMap<String, u64>,
    pub keys: BTreeMap<(String, String), (String, u64)>,
    pub deadlines: BTreeSet<(u64, String)>,
    pub contracts: BTreeMap<String, Contract>,
    pub pairs: BTreeMap<(String, String), i64>,
}

impl Tenant {
    pub fn visible(&self, actor: &str, id: &str) -> Result<&Contract> {
        self.contracts
            .get(id)
            .filter(|c| c.peer(actor).is_some())
            .ok_or("NOT_FOUND")
    }

    fn transition(&self, actor: &str, edit: Action) -> Result<Contract> {
        let revision = self.revision + 1;
        match edit {
            Action::Govern {
                id,
                executor,
                expected,
                deadline,
                policy,
            } => {
                let mut contract = self.transition(
                    actor,
                    Action::Expect {
                        id,
                        executor,
                        expected,
                        deadline,
                    },
                )?;
                policy.validate(self, &contract)?;
                contract.review = Some(Box::new(Review::new(*policy)));
                Ok(contract)
            }
            Action::Attest {
                id,
                version,
                value,
                reference,
            } => self.decide(actor, &id, version, Some(value), reference),
            Action::Escalate {
                id,
                version,
                reference,
            } => self.decide(actor, &id, version, None, reference),
            Action::Expect {
                id,
                executor,
                expected,
                deadline,
            } => {
                if actor == executor
                    || !self.registry.contains_key(&executor)
                    || self.disabled.contains(&executor)
                {
                    return Err("EXECUTOR");
                }
                if self.contracts.contains_key(&id) {
                    return Err("ID_IN_USE");
                }
                Ok(Contract {
                    id,
                    requester: actor.into(),
                    executor,
                    expected,
                    deadline,
                    revision,
                    reported: None,
                    status: Status::Pending,
                    review: None,
                })
            }
            Action::Withdraw { id } => {
                let mut c = self.visible(actor, &id)?.clone();
                if actor != c.requester {
                    return Err("ACCESS");
                }
                if c.review.as_ref().is_some_and(|r| r.method.is_some()) {
                    return Err("POLICY_LOCKED");
                }
                if c.status == Status::Withdrawn {
                    return Err("WITHDRAWN");
                }
                c.status = Status::Withdrawn;
                c.revision = revision;
                Ok(c)
            }
            Action::Report { .. } | Action::Correct { .. } => {
                let (id, version, value) = match edit {
                    Action::Report { id, outcome } => (id, None, outcome),
                    Action::Correct {
                        id,
                        version,
                        outcome,
                    } => (id, Some(version), outcome),
                    _ => unreachable!(),
                };
                let mut c = self.visible(actor, &id)?.clone();
                if actor != c.executor {
                    return Err("ACCESS");
                }
                if c.review.as_ref().is_some_and(|r| r.method.is_some()) {
                    return Err("POLICY_LOCKED");
                }
                if c.status == Status::Withdrawn {
                    return Err("WITHDRAWN");
                }
                match (version, c.reported.is_some()) {
                    (None, false) => (),
                    (Some(v), true) if v == c.revision => (),
                    _ => return Err("STALE"),
                }
                c.status = if value == c.expected {
                    Status::Resolved
                } else {
                    Status::Mismatched
                };
                c.reported = Some(value);
                if c.status == Status::Mismatched {
                    c.start_review();
                }
                c.revision = revision;
                Ok(c)
            }
        }
    }

    pub fn prepare(&self, text: &str) -> Result<Event> {
        let tokens: Vec<_> = text.split_ascii_whitespace().collect();
        match tokens.as_slice() {
            ["REGISTER", agent] if !self.registry.contains_key(*agent) => {
                Ok(Event::Register(checked(agent)?.to_owned()))
            }
            ["ACCESS", agent, flag @ ("ON" | "OFF")] if self.registry.contains_key(*agent) => {
                let enable = *flag == "ON";
                if enable != self.disabled.contains(*agent) {
                    return Err("ACCESS");
                }
                Ok(Event::Access(agent.to_string(), enable))
            }
            ["EDIT", agent, key, rest @ ..]
                if self.registry.contains_key(*agent) && !self.disabled.contains(*agent) =>
            {
                let key = checked(key)?.to_owned();
                if self.keys.contains_key(&(agent.to_string(), key.clone())) {
                    return Err("KEY_REUSE");
                }
                Ok(Event::Edit {
                    contract: self.transition(agent, Action::from_journal(rest)?)?,
                    retry: Some((agent.to_string(), key, text.into())),
                })
            }
            ["DUE", id, time] => {
                let now: u64 = time.parse().map_err(|_| "SYNTAX")?;
                let mut contract = self.contracts.get(*id).ok_or("NOT_FOUND")?.clone();
                if contract.status != Status::Pending || contract.deadline.is_none_or(|t| t > now) {
                    return Err("NOT_DUE");
                }
                contract.status = Status::Overdue;
                contract.revision = self.revision + 1;
                Ok(Event::Edit {
                    contract,
                    retry: None,
                })
            }
            _ => Err("SYNTAX"),
        }
    }

    pub fn pair_count(&self, c: &Contract) -> i64 {
        let was = self.contracts.get(&c.id).is_some_and(Contract::is_open);
        self.pairs.get(&c.endpoints()).copied().unwrap_or(0) + i64::from(c.is_open())
            - i64::from(was)
    }

    pub fn install(&mut self, event: Event) {
        self.revision += 1;
        match event {
            Event::Access(agent, enable) => {
                self.windows.remove(&agent);
                if enable {
                    self.disabled.remove(&agent);
                    self.resumed.insert(agent, self.revision);
                } else {
                    self.disabled.insert(agent);
                }
            }
            Event::Register(agent) => {
                self.registry.insert(agent, self.revision);
            }
            Event::Edit { contract, retry } => {
                if let Some((actor, key, text)) = retry {
                    self.keys.insert((actor, key), (text, self.revision));
                }
                if let Some(time) = contract.deadline {
                    let k = (time, contract.id.clone());
                    if contract.status == Status::Pending {
                        self.deadlines.insert(k);
                    } else {
                        self.deadlines.remove(&k);
                    }
                }
                let n = self.pair_count(&contract);
                if n == 0 {
                    self.pairs.remove(&contract.endpoints());
                } else {
                    self.pairs.insert(contract.endpoints(), n);
                }
                self.publish(&contract);
                self.contracts.insert(contract.id.clone(), contract);
            }
        }
    }
}
