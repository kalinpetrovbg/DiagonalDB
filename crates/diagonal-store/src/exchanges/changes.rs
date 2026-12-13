use super::{BTreeMap, Delivery, Error, ExchangeBook, Key, Result, Version};
use std::sync::mpsc::{self, Receiver, RecvError, SyncSender, TryRecvError};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeKind {
    Opened,
    Changed,
    Cleared,
}

/// One net transition. A cleared delivery may have two equal quantities
/// or two withdrawals. Both sides see the same sender and receiver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    pub before: Option<Delivery>,
    pub after: Delivery,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeBatch {
    pub revision: u64,
    pub recorded_us: i64,
    pub changes: Vec<Change>,
}

impl ChangeBatch {
    fn for_site(&self, site: &str) -> Option<Self> {
        let changes: Vec<_> = self
            .changes
            .iter()
            .filter(|c| c.after.exchange.partner(site).is_some())
            .cloned()
            .collect();
        (!changes.is_empty()).then_some(Self {
            revision: self.revision,
            recorded_us: self.recorded_us,
            changes,
        })
    }
}

/// Drain missed revisions first, then receive live batches. A disconnected
/// stream can be reopened using the last fully consumed revision.
pub struct Subscription {
    replay: std::vec::IntoIter<ChangeBatch>,
    receiver: Receiver<ChangeBatch>,
    _alive: Arc<()>,
}

impl Subscription {
    pub fn recv(&mut self) -> std::result::Result<ChangeBatch, RecvError> {
        self.replay.next().map_or_else(|| self.receiver.recv(), Ok)
    }

    pub fn try_recv(&mut self) -> std::result::Result<ChangeBatch, TryRecvError> {
        self.replay
            .next()
            .map_or_else(|| self.receiver.try_recv(), Ok)
    }
}

struct Watcher {
    site: String,
    alive: Weak<()>,
    sender: SyncSender<ChangeBatch>,
}

#[derive(Default)]
pub(super) struct Feed {
    // Exactly one entry per revision, even if it changed only matches.
    batches: Vec<ChangeBatch>,
    watchers: Vec<Watcher>,
}

impl ExchangeBook {
    // Publication after a successful commit and replay after reopening use
    // the same transition rules and the same period/ID order.
    pub(super) fn publish(
        &mut self,
        revision: u64,
        recorded_us: i64,
        pending: BTreeMap<Key, Delivery>,
    ) {
        let mut changes = Vec::new();
        for (key, delivery) in pending {
            let versions = self.versions.entry(key).or_default();
            let before = versions.last().map(|v| &v.delivery);
            let kind = match (
                before.is_some_and(Delivery::unresolved),
                delivery.unresolved(),
            ) {
                (false, true) => Some(ChangeKind::Opened),
                (true, false) => Some(ChangeKind::Cleared),
                (true, true) if before != Some(&delivery) => Some(ChangeKind::Changed),
                _ => None,
            };
            if let Some(kind) = kind {
                changes.push(Change {
                    kind,
                    before: before.cloned(),
                    after: delivery.clone(),
                });
            }
            versions.push(Version {
                revision,
                recorded_us,
                delivery,
            });
        }
        self.revision = revision;
        let batch = ChangeBatch {
            revision,
            recorded_us,
            changes,
        };
        self.feed.watchers.retain(|watcher| {
            watcher.alive.strong_count() > 0
                && batch
                    .for_site(&watcher.site)
                    .is_none_or(|event| watcher.sender.try_send(event).is_ok())
        });
        self.feed.batches.push(batch);
    }

    /// Return changes strictly after a known revision, filtered to one site.
    pub fn changes_since(&self, site: &str, after: u64) -> Result<Vec<ChangeBatch>> {
        if site.is_empty() || after > self.revision {
            return Err(Error::Invalid(
                "expected a site and a known revision".into(),
            ));
        }
        Ok(self.feed.batches[after as usize..]
            .iter()
            .filter_map(|b| b.for_site(site))
            .collect())
    }

    /// Register under the same mutable borrow as replay. A full live queue
    /// disconnects the stream instead of blocking commits or losing events silently.
    pub fn subscribe(&mut self, site: &str, after: u64) -> Result<Subscription> {
        let replay = self.changes_since(site, after)?.into_iter();
        let (sender, receiver) = mpsc::sync_channel(64);
        let alive = Arc::new(());
        self.feed.watchers.retain(|w| w.alive.strong_count() > 0);
        self.feed.watchers.push(Watcher {
            site: site.to_owned(),
            alive: Arc::downgrade(&alive),
            sender,
        });
        Ok(Subscription {
            replay,
            receiver,
            _alive: alive,
        })
    }
}
