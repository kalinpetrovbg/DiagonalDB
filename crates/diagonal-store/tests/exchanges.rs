use diagonal_store::exchanges::{ChangeKind, Exchange, ExchangeBook};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("diagonal-exchanges-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> ExchangeBook {
        ExchangeBook::open(&self.0).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn delivery(id: &str) -> Exchange {
    Exchange::new("2026-12-13", id, "London", "Paris")
}

#[test]
fn matching_totals_leave_two_deliveries_with_one_partner() {
    let dir = Dir::new("totals");
    let mut book = dir.open();
    let (a, b) = (delivery("A"), delivery("B"));
    let first = book
        .commit([
            a.sent(Some(120)),
            b.sent(Some(80)),
            a.received(Some(118)),
            b.received(Some(82)),
        ])
        .unwrap();
    assert_eq!(first, 1);
    let history = book.diagonal("Paris").unwrap();
    assert_eq!(history.deliveries.len(), 2);
    assert_eq!(history.partners, 1);
    assert_eq!(book.diagonal("London").unwrap(), history);
    assert_eq!(history.deliveries[0].sent, Some(120));
    assert_eq!(history.deliveries[1].received, Some(82));
    book.seal().unwrap();
    let second = book.commit([a.received(Some(120))]).unwrap();
    book.seal().unwrap();
    let remaining = book.diagonal("Paris").unwrap();
    assert_eq!(remaining.deliveries, history.deliveries[1..]);
    assert_eq!(book.commit([b.received(Some(80))]).unwrap(), 3);
    book.seal().unwrap();
    book.compact().unwrap();
    drop(book);
    let book = dir.open();
    for site in ["London", "Paris"] {
        assert_eq!(book.diagonal(site).unwrap().partners, 0);
        assert_eq!(book.at(site, 0).unwrap().partners, 0);
        assert_eq!(book.at(site, first).unwrap(), history);
        assert_eq!(book.at(site, second).unwrap(), remaining);
        assert_eq!(book.at(site, 3).unwrap(), book.diagonal(site).unwrap());
        assert!(book.at(site, 4).is_err());
    }
    let a_history = book.history(&a.period, &a.id);
    assert_eq!(a_history.len(), 2);
    assert_eq!(a_history[0].delivery.received, Some(118));
    assert_eq!(a_history[1].revision, second);
    assert_eq!(a_history[1].delivery.received, Some(120));
}

#[test]
fn arbitrary_names_periods_and_withdrawals_survive_log_replay() {
    let dir = Dir::new("names");
    let mut book = dir.open();
    let a = Exchange::new("x:y", "z", "@revisions", "Zürich\nWest");
    let b = Exchange::new("x", "y:z", "@revisions", "Paris");
    let c = Exchange::new("next", "z", "London", "@revisions");
    book.commit([
        a.sent(Some(0)),
        b.sent(Some(-1)),
        c.received(Some(i64::MAX)),
    ])
    .unwrap();
    assert_eq!(book.diagonal("@revisions").unwrap().partners, 3);
    let saved = book.diagonal("@revisions").unwrap();
    book.commit([a.sent(None), b.received(Some(-1))]).unwrap();
    assert!(book.diagonal("Zürich\nWest").unwrap().deliveries.is_empty());
    drop(book);
    let mut book = dir.open();
    assert_eq!(book.at("@revisions", 1).unwrap(), saved);
    assert_eq!(book.diagonal("@revisions").unwrap().partners, 1);
    assert_eq!(book.history("x:y", "z")[1].delivery.sent, None);
    assert_eq!(book.commit([a.received(Some(0))]).unwrap(), 3);
    assert_eq!(book.diagonal("@revisions").unwrap().partners, 2);
}

#[test]
fn invalid_batch_and_duplicate_cannot_change_history() {
    let dir = Dir::new("atomic");
    let mut book = dir.open();
    let a = delivery("A");
    let invalid = Exchange::new(&a.period, &a.id, "Paris", "London");
    assert!(book
        .commit([a.sent(Some(5)), invalid.sent(Some(9))])
        .is_err());
    assert_eq!(book.revision(), 0);
    assert_eq!(book.commit([a.sent(None)]).unwrap(), 0);
    assert_eq!(book.commit([a.sent(Some(7)), a.sent(Some(6))]).unwrap(), 1);
    assert_eq!(book.commit([a.sent(Some(6))]).unwrap(), 1);
    assert!(book
        .commit([a.sent(Some(2)), invalid.received(Some(1))])
        .is_err());
    for bad in [delivery(""), Exchange::new("P", "Z", "Paris", "Paris")] {
        assert!(book.commit([bad.sent(Some(10))]).is_err());
    }
    drop(book);
    let book = dir.open();
    assert_eq!(book.revision(), 1);
    assert_eq!(book.history(&a.period, &a.id)[0].delivery.sent, Some(6));
    assert!(book.history("other", "A").is_empty());
}

#[test]
fn replay_and_live_changes_use_the_same_batch_order_and_site_scope() {
    let dir = Dir::new("stream");
    let mut book = dir.open();
    let (a, b) = (delivery("long identifier"), delivery("B"));
    let c = Exchange::new("2026-12-13", "C", "Berlin", "Tokyo");
    let mut paris = book.subscribe("Paris", 0).unwrap();
    book.commit([
        a.sent(Some(120)),
        b.sent(Some(80)),
        b.received(Some(82)),
        c.sent(Some(4)),
    ])
    .unwrap();
    let opened = paris.try_recv().unwrap();
    assert_eq!(opened.revision, 1);
    assert_eq!(opened.changes.len(), 2);
    assert_eq!(opened.changes[0].after.exchange, b);
    assert!(opened.changes.iter().all(|c| c.kind == ChangeKind::Opened));
    let mut unresolved: BTreeMap<_, _> = book
        .diagonal("Paris")
        .unwrap()
        .deliveries
        .into_iter()
        .map(|d| (d.exchange.clone(), d))
        .collect();
    drop(paris);
    book.commit([a.received(Some(118)), c.received(Some(4))])
        .unwrap();
    assert_eq!(book.commit([a.received(Some(118))]).unwrap(), 2);
    book.commit([a.received(Some(120))]).unwrap();
    book.seal().unwrap();
    drop(book);
    let mut book = dir.open();
    let mut paris = book.subscribe("Paris", opened.revision).unwrap();
    // A live correction can arrive while two older batches await replay.
    book.commit([b.received(Some(80))]).unwrap();
    for (revision, expected) in [
        (2, ChangeKind::Changed),
        (3, ChangeKind::Cleared),
        (4, ChangeKind::Cleared),
    ] {
        let batch = paris.try_recv().unwrap();
        assert_eq!(batch.revision, revision);
        assert_eq!(batch.changes.len(), 1);
        let delta = &batch.changes[0];
        assert_eq!(delta.kind, expected);
        assert_eq!(unresolved.get(&delta.after.exchange), delta.before.as_ref());
        if expected == ChangeKind::Cleared {
            unresolved.remove(&delta.after.exchange);
        } else {
            unresolved.insert(delta.after.exchange.clone(), delta.after.clone());
        }
        assert_eq!(
            unresolved.values().cloned().collect::<Vec<_>>(),
            book.at("Paris", revision).unwrap().deliveries
        );
    }
    assert_eq!(paris.try_recv(), Err(TryRecvError::Empty));
    assert!(book.diagonal("Paris").unwrap().deliveries.is_empty());
    assert_eq!(book.changes_since("Paris", 0).unwrap()[0], opened);
    assert_eq!(book.changes_since("Berlin", 0).unwrap().len(), 2);
    assert!(book.changes_since("London", 5).is_err());
    assert!(book.subscribe("", 0).is_err());
}

#[test]
fn a_slow_subscriber_can_resume_from_the_last_delivered_revision() {
    let dir = Dir::new("slow");
    let mut book = dir.open();
    let a = delivery("A");
    let mut slow = book.subscribe("Paris", 0).unwrap();
    for n in 1..=66 {
        book.commit([a.sent(Some(n))]).unwrap();
    }
    for n in 1..=64 {
        assert_eq!(slow.try_recv().unwrap().revision, n);
    }
    assert_eq!(slow.try_recv(), Err(TryRecvError::Disconnected));
    let mut resumed = book.subscribe("Paris", 64).unwrap();
    assert_eq!(resumed.recv().unwrap().revision, 65);
    assert_eq!(resumed.recv().unwrap().revision, 66);
    book.commit([a.sent(None)]).unwrap();
    assert_eq!(
        resumed.try_recv().unwrap().changes[0].kind,
        ChangeKind::Cleared
    );
}

#[test]
fn an_independent_map_matches_both_diagonals_after_every_batch() {
    let dir = Dir::new("model");
    let mut book = dir.open();
    let mut model = BTreeMap::new();
    for i in 0..96 {
        let key = delivery(&format!("{:02}", i % 7));
        let quantity = (i % 5 != 0).then_some((i % 3) as i64);
        let (sent, received) = model.entry(key.clone()).or_insert((None, None));
        let report = if i % 2 == 0 {
            *sent = quantity;
            key.sent(quantity)
        } else {
            *received = quantity;
            key.received(quantity)
        };
        let revision = book.commit([report.clone(), report]).unwrap();
        let expected: Vec<_> = model
            .iter()
            .filter(|(_, (a, b))| a != b)
            .map(|(key, (a, b))| (key.clone(), *a, *b))
            .collect();
        for site in ["London", "Paris"] {
            let current = book.diagonal(site).unwrap();
            assert_eq!(current, book.at(site, revision).unwrap());
            assert_eq!(current.partners, usize::from(!expected.is_empty()));
            let actual: Vec<_> = current
                .deliveries
                .into_iter()
                .map(|d| (d.exchange, d.sent, d.received))
                .collect();
            assert_eq!(actual, expected);
        }
        if i % 31 == 0 {
            book.seal().unwrap();
            drop(book);
            book = dir.open();
        }
    }
}

#[test]
fn explicit_null_differs_from_missing_and_zero_across_reopen() {
    use diagonal_store::Value;
    let dir = Dir::new("null");
    let mut book = dir.open();
    let a = delivery("A");
    assert_eq!(book.commit([a.sent_null()]).unwrap(), 1);
    assert_eq!(book.commit([a.sent_null()]).unwrap(), 1);
    let initial = book.diagonal("Paris").unwrap();
    let d = &initial.deliveries[0];
    assert_eq!(d.sent_value(), Some(Value::Null));
    assert_eq!(d.received_value(), None);
    book.commit([a.received(Some(0))]).unwrap();
    assert_eq!(book.diagonal("London").unwrap().partners, 1);
    book.commit([a.received_null()]).unwrap();
    assert!(book.diagonal("Paris").unwrap().deliveries.is_empty());
    book.commit([a.sent(None)]).unwrap();
    book.seal().unwrap();
    book.compact().unwrap();
    drop(book);
    let book = dir.open();
    assert_eq!(initial, book.at("Paris", 1).unwrap());
    assert_eq!(
        book.at("Paris", 2).unwrap().deliveries[0].received_value(),
        Some(Value::Int(0))
    );
    assert_eq!(book.at("Paris", 3).unwrap().partners, 0);
    for site in ["London", "Paris"] {
        let view = book.diagonal(site).unwrap();
        assert_eq!(view.deliveries[0].sent_value(), None);
        assert_eq!(view.deliveries[0].received_value(), Some(Value::Null));
    }
}
