#[path = "agents/resolution.rs"]
mod resolution;

use diagonal_store::agents::{Action, AgentBook, Identity, Outcome, Reason, Status};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("agents-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn open(&self) -> AgentBook {
        AgentBook::open(&self.0).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn agent(tenant: &str, name: &str) -> Identity {
    Identity::new(tenant, name).unwrap()
}
fn command(s: &str) -> Action {
    Action::try_from(s.split_ascii_whitespace().collect::<Vec<_>>().as_slice()).unwrap()
}

#[test]
fn tenant_roles_deadlines_and_retries_survive_restart() {
    let dir = Temp::new("auth");
    let mut book = dir.open();
    let a = agent("north", "finance");
    let b = agent("north", "accounting");
    let other = agent("north", "inventory");
    let twin = agent("south", "finance");
    let second = agent("south", "accounting");
    assert!(Identity::new("north", "south/finance").is_err());
    assert_eq!(book.resolve(&a, "finance"), Err("UNREGISTERED"));
    for who in [&a, &b, &other, &twin, &second] {
        book.register(who).unwrap();
    }
    assert_eq!(book.register(&a), Ok(1));
    assert_eq!(book.resolve(&b, "finance"), Ok(1));
    assert_eq!(book.resolve(&twin, "inventory"), Err("NOT_FOUND"));
    let create = command("EXPECT invoice accounting s:posted 50 exact-v1");
    let late = command("REPORT invoice FAILED");
    assert_eq!(book.apply(&b, "exec", late.clone()), Err("NOT_FOUND"));
    assert_eq!(book.apply(&a, "open", create.clone()), Ok(4));
    assert_eq!(book.apply(&a, "open", create.clone()), Ok(4));
    assert_eq!(book.apply(&a, "open", late.clone()), Err("KEY_REUSE"));
    assert_eq!(book.contract(&other, "invoice"), Err("NOT_FOUND"));
    assert_eq!(book.contract(&twin, "invoice"), Err("NOT_FOUND"));
    assert_eq!(book.apply(&other, "exec", late.clone()), Err("NOT_FOUND"));
    assert_eq!(book.apply(&a, "exec", late.clone()), Err("ACCESS"));
    assert_eq!(
        book.apply(&b, "drop", command("WITHDRAW invoice")),
        Err("ACCESS")
    );
    assert_eq!(book.apply(&twin, "open", create), Ok(3));
    book.advance("north", 49).unwrap();
    assert_eq!(
        book.contract(&a, "invoice").unwrap().status,
        Status::Pending
    );
    assert!(book.verify(&b).unwrap().contracts.is_empty());
    book.advance("north", 50).unwrap();
    book.advance("north", 90).unwrap();
    let past = book.verify(&a).unwrap();
    assert_eq!(past.revision, 5);
    assert_eq!(past.contracts[0].reason(), Some(Reason::Deadline));
    assert_eq!(
        book.contract(&twin, "invoice").unwrap().status,
        Status::Pending
    );
    assert_eq!(book.apply(&b, "exec", late.clone()), Ok(6));
    assert_eq!(
        book.verify(&b).unwrap().contracts[0].reason(),
        Some(Reason::Failed)
    );
    assert_eq!(
        book.apply(&b, "stale", command("CORRECT invoice 5 s:posted")),
        Err("STALE")
    );
    assert_eq!(
        book.apply(&b, "fix", command("CORRECT invoice 6 s:posted")),
        Ok(7)
    );
    assert!(book.verify(&a).unwrap().contracts.is_empty());
    book.seal().unwrap();
    book.compact().unwrap();
    drop(book);
    let mut book = dir.open();
    assert_eq!(book.resolve(&b, "finance"), Ok(1));
    assert_eq!(book.contract(&other, "invoice"), Err("NOT_FOUND"));
    assert_eq!(book.apply(&b, "exec", late), Ok(6));
    assert_eq!(
        book.contract(&b, "invoice").unwrap().status,
        Status::Resolved
    );
    assert_eq!(book.verify(&a).unwrap().revision, 7);
    book.advance("south", 50).unwrap();
    assert_eq!(book.verify(&twin).unwrap().affected_peers, 1);
    assert_eq!(
        book.apply(&twin, "close", command("WITHDRAW invoice")),
        Ok(5)
    );
    assert_eq!(
        book.apply(&second, "new", command("REPORT invoice NULL")),
        Err("WITHDRAWN")
    );
    assert!(book.verify(&second).unwrap().contracts.is_empty());
}

#[test]
fn multiple_tasks_per_peer_distinguish_unknown_null_missing_and_types() {
    let dir = Temp::new("types");
    let mut book = dir.open();
    let a = agent("acme", "sales");
    let b = agent("acme", "inventory");
    for who in [&a, &b] {
        book.register(who).unwrap();
    }
    for (id, value) in [("A", "NULL"), ("B", "i:0"), ("C", "s:0"), ("D", "i:0")] {
        book.apply(
            &a,
            id,
            command(&format!("EXPECT {id} inventory {value} - exact-v1")),
        )
        .unwrap();
    }
    assert_eq!(book.contract(&b, "A").unwrap().reported, None);
    for (id, value) in [("A", "NULL"), ("B", "UNKNOWN"), ("C", "i:0"), ("D", "i:10")] {
        book.apply(&b, id, command(&format!("REPORT {id} {value}")))
            .unwrap();
    }
    assert_eq!(
        book.contract(&a, "A").unwrap().reported,
        Some(Outcome::Null)
    );
    let view = book.verify(&a).unwrap();
    assert_eq!(view, book.verify(&b).unwrap());
    assert_eq!((view.affected_peers, view.contracts.len()), (1, 3));
    assert_eq!(
        view.contracts
            .iter()
            .map(|c| c.reason().unwrap())
            .collect::<Vec<_>>(),
        [Reason::Unknown, Reason::Type, Reason::Value]
    );
    book.apply(&b, "fix", command("CORRECT D 10 i:0")).unwrap();
    book.apply(&a, "done", command("WITHDRAW B")).unwrap();
    let after = book.verify(&a).unwrap();
    assert_eq!((after.affected_peers, after.contracts.len()), (1, 1));
    assert_eq!(after.contracts[0].id, "C");
    assert_eq!(book.verify(&b).unwrap(), after);
    drop(book);
    assert_eq!(dir.open().verify(&a).unwrap(), after);
}

// Workers only share the book lock. Record the observed serialization order.
// Recompute the expected side values and peer counts afterwards without
// calling any comparison, indexing or transition function from the store.
#[test]
fn concurrent_sparse_and_dense_traces_match_a_separate_model() {
    for percent in [5, 85] {
        let dir = Temp::new(&format!("trace-{percent}"));
        let mut book = dir.open();
        let names = ["sales", "inventory", "purchasing", "finance"];
        let ids = names.map(|s| agent("demo", s));
        for id in &ids {
            book.register(id).unwrap();
        }
        let mut expected = BTreeMap::new();
        for n in 0..48 {
            let from = n % 4;
            let to = (from + 1 + (n / 4) % 3) % 4;
            let id = format!("t{n:02}");
            let value = n as i64 - 17;
            book.apply(
                &ids[from],
                &id,
                Action::Expect {
                    id: id.clone(),
                    executor: names[to].into(),
                    expected: Outcome::Integer(value),
                    deadline: None,
                },
            )
            .unwrap();
            expected.insert(id, (from, to, value, None));
        }
        let initial = book.diagonal(&ids[0]).unwrap().revision;
        let shared = Mutex::new(book);
        let mut trace = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|worker| {
                    let (shared, ids) = (&shared, &ids);
                    scope.spawn(move || {
                        let mut seed = 127u64 + worker as u64;
                        let mut edits = Vec::new();
                        for i in 0..36 {
                            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                            let n = if i < 12 {
                                worker + 4 * i
                            } else {
                                ((seed >> 32) % 48) as usize
                            };
                            let to = (n % 4 + 1 + (n / 4) % 3) % 4;
                            let id = format!("t{n:02}");
                            let val = n as i64 - 17 + i64::from(seed % 100 < percent);
                            let mut book = shared.lock().unwrap();
                            let c = book.contract(&ids[to], &id).unwrap();
                            let outcome = Outcome::Integer(val);
                            let action = if c.reported.is_none() {
                                Action::Report {
                                    id: id.clone(),
                                    outcome,
                                }
                            } else {
                                Action::Correct {
                                    id: id.clone(),
                                    version: c.revision,
                                    outcome,
                                }
                            };
                            let key = format!("worker{worker}-{i}");
                            let rev = book.apply(&ids[to], &key, action.clone()).unwrap();
                            if i % 4 == 0 {
                                assert_eq!(book.apply(&ids[to], &key, action), Ok(rev));
                            }
                            let views = ids.each_ref().map(|id| book.verify(id).unwrap());
                            drop(book);
                            edits.push((rev, id, val, views));
                        }
                        edits
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        trace.sort_by_key(|step| step.0);
        for (i, (rev, id, val, views)) in trace.into_iter().enumerate() {
            assert_eq!(rev, initial + i as u64 + 1);
            expected.get_mut(&id).unwrap().3 = Some(val);
            for (who, view) in views.iter().enumerate() {
                let mut peers = BTreeSet::new();
                let mut differences = Vec::new();
                for (id, &(a, b, want, seen)) in &expected {
                    if (who == a || who == b) && seen.is_some_and(|got| got != want) {
                        peers.insert(if a == who { b } else { a });
                        differences.push((id.clone(), names[a], names[b], want, seen.unwrap()));
                    }
                }
                let actual = view
                    .contracts
                    .iter()
                    .map(|c| {
                        assert_eq!(c.status, Status::Mismatched);
                        assert_eq!(c.reason(), Some(Reason::Value));
                        let (Outcome::Integer(want), Some(Outcome::Integer(got))) =
                            (&c.expected, &c.reported)
                        else {
                            panic!("wrong outcome types")
                        };
                        (
                            c.id.clone(),
                            c.requester.as_str(),
                            c.executor.as_str(),
                            *want,
                            *got,
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(view.revision, rev);
                assert_eq!(view.affected_peers, peers.len());
                assert_eq!(actual, differences);
            }
        }
        let book = shared.into_inner().unwrap();
        let views = ids.each_ref().map(|id| book.verify(id).unwrap());
        drop(book);
        let book = dir.open();
        assert_eq!(views, ids.each_ref().map(|id| book.verify(id).unwrap()));
    }
}

#[test]
fn slow_agents_resnapshot_only_after_a_real_gap() {
    use diagonal_store::agents::{Kind, REPLAY_LIMIT};
    let dir = Temp::new("window");
    let mut book = dir.open();
    let a = agent("acme", "sales");
    let b = agent("acme", "stock");
    let observer = agent("acme", "unrelated");
    let twin = agent("other", "sales");
    for id in [&a, &b, &observer, &twin] {
        book.register(id).unwrap();
    }
    let start = book
        .apply(&a, "make", command("EXPECT item stock i:0 10 exact-v1"))
        .unwrap();
    book.advance("acme", 10).unwrap();
    assert_eq!(
        book.changes_since(&a, start).unwrap().events[0].kind,
        Kind::Overdue
    );
    let first = book.apply(&b, "first", command("REPORT item i:1")).unwrap();
    assert_eq!(
        book.changes_since(&a, start).unwrap().events[1].kind,
        Kind::Changed
    );
    let mut at = first;
    for n in 0..REPLAY_LIMIT {
        let request = format!("CORRECT item {at} i:{}", n + 2);
        at = book
            .apply(&b, &format!("edit{n}"), command(&request))
            .unwrap();
    }
    assert_eq!(book.changes_since(&a, first - 1), Err("RESYNC"));
    let batch = book.changes_since(&a, first).unwrap();
    assert_eq!(batch.events.len(), REPLAY_LIMIT);
    assert_eq!(batch.events.last().unwrap().contract.revision, at);
    for (i, event) in batch.events.iter().enumerate() {
        assert_eq!(event.contract.revision, first + 1 + i as u64);
        assert_eq!(event.kind, Kind::Changed);
    }
    assert_eq!(book.changes_since(&a, at + 1), Err("RESYNC"));
    assert!(book.changes_since(&observer, 0).unwrap().events.is_empty());
    assert!(book.changes_since(&twin, 0).unwrap().events.is_empty());
    book.seal().unwrap();
    book.compact().unwrap();
    drop(book);
    let mut book = dir.open();
    assert_eq!(book.changes_since(&a, first - 1), Err("RESYNC"));
    assert_eq!(book.changes_since(&b, first).unwrap(), batch);
    let snapshot = book.diagonal(&a).unwrap();
    assert_eq!(snapshot.contracts[0], batch.events.last().unwrap().contract);
    book.apply(&a, "cancel", command("WITHDRAW item")).unwrap();
    let clear = book.changes_since(&b, snapshot.revision).unwrap();
    assert_eq!(clear.events.len(), 1);
    assert_eq!(clear.events[0].kind, Kind::Resolved);
    assert_eq!(clear.events[0].contract.status, Status::Withdrawn);
    assert!(book
        .changes_since(&a, clear.revision)
        .unwrap()
        .events
        .is_empty());
    assert!(book.verify(&a).unwrap().contracts.is_empty());
}
