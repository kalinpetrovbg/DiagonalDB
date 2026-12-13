//! Reconcile multiple independently identified deliveries per partner.
//! A revision records the net change of one successful batch. Periods are
//! business identifiers, independent of the order corrections arrived.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::codec::corrupt;
use crate::{Error, Mirror, Options, Result, Store, Tx, Value};

mod changes;
pub use changes::{Change, ChangeBatch, ChangeKind, Subscription};

const JOURNAL: &str = "@revisions";
type Key = (String, String);

/// A delivery ID is unique within one period. The route is immutable.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Exchange {
    pub period: String,
    pub id: String,
    pub sender: String,
    pub receiver: String,
}

impl Exchange {
    pub fn new(period: &str, id: &str, sender: &str, receiver: &str) -> Self {
        Self {
            period: period.into(),
            id: id.into(),
            sender: sender.into(),
            receiver: receiver.into(),
        }
    }

    pub fn sent(&self, quantity: Option<i64>) -> Report {
        Report {
            exchange: self.clone(),
            sent: true,
            quantity,
            explicit_null: false,
        }
    }

    pub fn received(&self, quantity: Option<i64>) -> Report {
        Report {
            exchange: self.clone(),
            sent: false,
            quantity,
            explicit_null: false,
        }
    }

    /// Record a statement with an unknown quantity, distinct from a withdrawal.
    pub fn sent_null(&self) -> Report {
        Report {
            explicit_null: true,
            ..self.sent(None)
        }
    }

    pub fn received_null(&self) -> Report {
        Report {
            explicit_null: true,
            ..self.received(None)
        }
    }

    fn key(&self) -> Key {
        (self.period.clone(), self.id.clone())
    }

    fn partner(&self, site: &str) -> Option<&str> {
        if self.sender == site {
            Some(&self.receiver)
        } else if self.receiver == site {
            Some(&self.sender)
        } else {
            None
        }
    }

    fn valid(&self) -> bool {
        self.sender != self.receiver
            && [&self.period, &self.id, &self.sender, &self.receiver]
                .iter()
                .all(|s| !s.is_empty())
    }

    // Lengths in UTF-8 bytes keep arbitrary names, including colons and
    // embedded newlines, distinct. Sites and revisions use other prefixes.
    fn node(&self) -> String {
        let mut node = String::from("d");
        for field in [&self.period, &self.id, &self.sender, &self.receiver] {
            node.push_str(&field.len().to_string());
            node.push(':');
            node.push_str(field);
        }
        node
    }

    fn decode(node: &str) -> Result<Self> {
        let invalid = || corrupt("invalid delivery identity");
        let mut rest = node.strip_prefix('d').ok_or_else(invalid)?;
        let mut field = || -> Result<String> {
            let (len, data) = rest.split_once(':').ok_or_else(invalid)?;
            let n = len.parse::<usize>().map_err(|_| invalid())?;
            let (value, tail) = data.split_at_checked(n).ok_or_else(invalid)?;
            rest = tail;
            Ok(value.to_owned())
        };
        let item = Self {
            period: field()?,
            id: field()?,
            sender: field()?,
            receiver: field()?,
        };
        if !item.valid() || item.node() != node {
            return Err(invalid());
        }
        Ok(item)
    }
}

/// An absolute quantity on one side. None withdraws a previous report.
#[derive(Clone, Debug)]
pub struct Report {
    exchange: Exchange,
    sent: bool,
    quantity: Option<i64>,
    explicit_null: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Delivery {
    pub exchange: Exchange,
    /// Numeric projections. Use sent_value and received_value to distinguish null from missing.
    pub sent: Option<i64>,
    pub received: Option<i64>,
    sent_null: bool,
    received_null: bool,
}

impl Delivery {
    pub fn sent_value(&self) -> Option<Value> {
        self.sent
            .map(Value::Int)
            .or(self.sent_null.then_some(Value::Null))
    }

    pub fn received_value(&self) -> Option<Value> {
        self.received
            .map(Value::Int)
            .or(self.received_null.then_some(Value::Null))
    }

    pub fn unresolved(&self) -> bool {
        self.sent_value() != self.received_value()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Version {
    pub revision: u64,
    /// UTC microseconds sampled just before submitting this batch.
    pub recorded_us: i64,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub revision: u64,
    pub partners: usize,
    pub deliveries: Vec<Delivery>,
}

fn snapshot(site: &str, revision: u64, mut deliveries: Vec<Delivery>) -> Snapshot {
    deliveries.sort_by(|a, b| a.exchange.cmp(&b.exchange));
    let partners = deliveries
        .iter()
        .filter_map(|d| d.exchange.partner(site))
        .collect::<BTreeSet<_>>()
        .len();
    Snapshot {
        revision,
        partners,
        deliveries,
    }
}

/// Owns the paired matrix in a dedicated subdirectory. A mutable borrow
/// serializes a batch with publication of the corresponding in-memory view.
pub struct ExchangeBook {
    db: Store,
    revision: u64,
    versions: BTreeMap<Key, Vec<Version>>,
    feed: changes::Feed,
}

// The v1 journal already uses Null for an absent side. Keep that encoding
// readable and reserve a distinct tag for a present but unknown quantity.
fn journal(value: Option<Value>) -> Value {
    match value {
        None => Value::Null,
        Some(Value::Null) => Value::Str("null".into()),
        Some(n) => n,
    }
}

fn quantity(value: Option<Value>) -> Result<(Option<i64>, bool)> {
    match value {
        Some(Value::Int(n)) => Ok((Some(n), false)),
        Some(Value::Null) => Ok((None, false)),
        Some(Value::Str(tag)) if tag == "null" => Ok((None, true)),
        _ => Err(corrupt("invalid historical quantity")),
    }
}

fn cell(tx: &mut Tx, row: &str, col: &str, quantity: Option<Value>) {
    match quantity {
        Some(n) => tx.set(row, col, n),
        None => tx.remove(row, col),
    };
}

impl ExchangeBook {
    /// Rebuild the version index from immutable revision rows after reopening.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let db = Store::open_paired(root.as_ref().join("exchanges-v1"), Options::default())?;
        let mut book = Self {
            db,
            revision: 0,
            versions: BTreeMap::new(),
            feed: changes::Feed::default(),
        };
        if let Some(journal) = book.db.row(JOURNAL) {
            for (row, value) in journal.fields {
                if row == JOURNAL {
                    continue;
                }
                let revision = book.revision + 1;
                let Value::Int(recorded_us) = value else {
                    return Err(corrupt("invalid revision time"));
                };
                if row != format!("r{revision:020}") {
                    return Err(corrupt("missing revision"));
                }
                let mut entries = book.db.row_and_column(&row)?;
                let timestamp = Some(Value::Int(recorded_us));
                if entries.remove(JOURNAL)
                    != Some(Mirror {
                        forward: timestamp.clone(),
                        reverse: timestamp,
                    })
                    || entries.is_empty()
                {
                    return Err(corrupt("incomplete revision"));
                }
                let mut pending = BTreeMap::new();
                for (node, values) in entries {
                    let exchange = Exchange::decode(&node)?;
                    let key = exchange.key();
                    if let Some(previous) = book.versions.get(&key).and_then(|v| v.last()) {
                        if previous.delivery.exchange != exchange || previous.revision >= revision {
                            return Err(corrupt("conflicting delivery identity"));
                        }
                    }
                    let (sent, sent_null) = quantity(values.forward)?;
                    let (received, received_null) = quantity(values.reverse)?;
                    let delivery = Delivery {
                        exchange,
                        sent,
                        received,
                        sent_null,
                        received_null,
                    };
                    if pending.insert(key, delivery).is_some() {
                        return Err(corrupt("duplicate delivery"));
                    }
                }
                book.publish(revision, recorded_us, pending);
            }
        }
        Ok(book)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn history(&self, period: &str, id: &str) -> &[Version] {
        self.versions
            .get(&(period.to_owned(), id.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// Apply both sides atomically. The last report per side wins. An
    /// unchanged batch returns the current revision without writing.
    pub fn commit(&mut self, reports: impl IntoIterator<Item = Report>) -> Result<u64> {
        let mut pending = BTreeMap::new();
        for report in reports {
            let x = report.exchange;
            if !x.valid() {
                return Err(Error::Invalid(
                    "expected a period, ID and two distinct sites".into(),
                ));
            }
            let key = x.key();
            let d = pending.entry(key.clone()).or_insert_with(|| {
                self.versions
                    .get(&key)
                    .and_then(|v| v.last())
                    .map(|v| v.delivery.clone())
                    .unwrap_or_else(|| Delivery {
                        exchange: x.clone(),
                        sent: None,
                        received: None,
                        sent_null: false,
                        received_null: false,
                    })
            });
            if d.exchange != x {
                return Err(Error::Invalid("delivery route changed".into()));
            }
            if report.sent {
                d.sent = report.quantity;
                d.sent_null = report.explicit_null;
            } else {
                d.received = report.quantity;
                d.received_null = report.explicit_null;
            }
        }
        pending.retain(
            |key, d| match self.versions.get(key).and_then(|v| v.last()) {
                Some(old) => old.delivery != *d,
                None => d.sent_value().is_some() || d.received_value().is_some(),
            },
        );
        if pending.is_empty() {
            return Ok(self.revision);
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| Error::Invalid("revision overflow".into()))?;
        let row = format!("r{revision:020}");
        let mut tx = Tx::new();
        for d in pending.values() {
            let node = d.exchange.node();
            // Both sites see the same unresolved delivery on their native
            // diagonal. Each site's own quantity is in its row.
            for (name, own, other) in [
                (&d.exchange.sender, d.sent_value(), d.received_value()),
                (&d.exchange.receiver, d.received_value(), d.sent_value()),
            ] {
                let site = format!("s{name}");
                cell(&mut tx, &site, &node, own);
                cell(&mut tx, &node, &site, other);
            }
            tx.set(&row, &node, journal(d.sent_value())).set(
                &node,
                &row,
                journal(d.received_value()),
            );
        }
        let recorded_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Invalid("clock before Unix epoch".into()))?
            .as_micros() as i64;
        tx.set(JOURNAL, &row, recorded_us)
            .set(&row, JOURNAL, recorded_us);
        self.db.commit(tx)?;
        self.publish(revision, recorded_us, pending);
        Ok(revision)
    }

    /// Read only the unresolved delivery nodes from the native diagonal.
    pub fn diagonal(&self, site: &str) -> Result<Snapshot> {
        let mut deliveries = Vec::new();
        for diff in self.db.diagonal(&format!("s{site}"))? {
            let exchange = Exchange::decode(&diff.peer)?;
            let Some(v) = self.versions.get(&exchange.key()).and_then(|vs| vs.last()) else {
                return Err(corrupt("unknown delivery on diagonal"));
            };
            let d = &v.delivery;
            let (a, b) = if exchange.sender == site {
                (d.sent_value(), d.received_value())
            } else {
                (d.received_value(), d.sent_value())
            };
            if d.exchange != exchange
                || exchange.partner(site).is_none()
                || diff.values.forward != a
                || diff.values.reverse != b
            {
                return Err(corrupt("diagonal disagrees with delivery history"));
            }
            deliveries.push(d.clone());
        }
        Ok(snapshot(site, self.revision, deliveries))
    }

    /// Reconstruct the unresolved deliveries at a committed revision.
    pub fn at(&self, site: &str, revision: u64) -> Result<Snapshot> {
        if revision > self.revision {
            return Err(Error::Invalid("unknown revision".into()));
        }
        let deliveries = self
            .versions
            .values()
            .filter_map(|versions| {
                let i = versions.partition_point(|v| v.revision <= revision);
                let d = &versions.get(i.checked_sub(1)?)?.delivery;
                (d.unresolved() && d.exchange.partner(site).is_some()).then(|| d.clone())
            })
            .collect();
        Ok(snapshot(site, revision, deliveries))
    }

    pub fn seal(&self) -> Result<()> {
        self.db.seal()
    }
    pub fn compact(&self) -> Result<()> {
        self.db.compact()
    }
}
