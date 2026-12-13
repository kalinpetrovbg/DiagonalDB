//! Stop only a dedicated test subprocess. The parent owns the acknowledgement
//! transcript and the data directory. No checkpoint exists in a library build.
use crate::{Difference, Mirror, Options, Store, Tx, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

const WORKERS: usize = 4;
const ROUND: usize = WORKERS * 4;
const POINTS: [&str; 8] = [
    "commit-before-write",
    "commit-before-sync",
    "commit-after-sync",
    "seal-after-rotation",
    "seal-before-manifest",
    "seal-after-manifest",
    "compact-before-manifest",
    "compact-after-manifest",
];

struct Stop {
    point: String,
    action: Box<dyn FnOnce()>,
}

thread_local! {
    static STOP: RefCell<Option<Stop>> = const { RefCell::new(None) };
}

pub(crate) fn checkpoint(point: &str) {
    let stop = STOP.with(|slot| slot.borrow_mut().take_if(|s| s.point == point));
    if let Some(stop) = stop {
        (stop.action)();
        loop {
            thread::park();
        }
    }
}

// Each worker owns a changing report plus unique pairs that cannot be
// overwritten by later batches. All workers share the three hub counters.
fn commit(db: &Store, id: usize) {
    let ticket = format!("t{id}");
    let worker = format!("w{}", id % WORKERS);
    let value = id as i64 + 1;
    let mut tx = Tx::new();
    tx.set("London", &ticket, value)
        .set(&ticket, "London", value - (id % 2) as i64)
        .set(&ticket, "Berlin", value)
        .set(&worker, "Paris", value);
    if (id / WORKERS).is_multiple_of(2) {
        tx.set("Paris", &worker, value);
    } else {
        tx.remove("Paris", &worker);
    }
    db.commit(tx).unwrap();
    println!("\nACK {id}");
}

fn round(db: &Store, first: usize) {
    let start = Barrier::new(WORKERS);
    thread::scope(|s| {
        for w in 0..WORKERS {
            let start = &start;
            s.spawn(move || {
                start.wait();
                for id in (first + w..first + ROUND).step_by(WORKERS) {
                    commit(db, id);
                }
            });
        }
    });
}

fn writer(root: &Path, point: &str) {
    let db = Arc::new(Store::open_paired(root.join("store"), Options::default()).unwrap());
    for pass in 0..3 {
        round(&db, pass * ROUND);
        if pass < 2 {
            db.seal().unwrap();
        }
    }
    let during_maintenance = !point.starts_with("commit-");
    let ready = root.join("ready");
    let active = Arc::clone(&db);
    STOP.with(|slot| {
        *slot.borrow_mut() = Some(Stop {
            point: point.to_owned(),
            action: Box::new(move || {
                if during_maintenance {
                    // The maintenance thread has released the seal gate. Make
                    // fresh commits to the active log while it is suspended.
                    round(&active, 3 * ROUND);
                }
                io::stdout().flush().unwrap();
                fs::write(ready, b"ready").unwrap();
            }),
        })
    });
    if point.starts_with("seal-") {
        db.seal().unwrap();
    } else if point.starts_with("compact-") {
        db.compact().unwrap();
    } else {
        commit(&db, 3 * ROUND);
    }
    panic!("missed checkpoint {point}");
}

fn stop_child(root: &Path, point: &str, test: &str) -> BTreeSet<usize> {
    let transcript = root.join("acks");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("DIAGONAL_TEST_CHILD", root)
        .env("DIAGONAL_TEST_POINT", point)
        .stdout(Stdio::from(fs::File::create(&transcript).unwrap()))
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !root.join("ready").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!(
                "child exited at {point} with {status}: {}",
                fs::read_to_string(&transcript).unwrap()
            );
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timeout at {point}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let ids: BTreeSet<_> = fs::read_to_string(transcript)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("ACK "))
        .map(|id| id.parse().unwrap())
        .collect();
    ids
}

fn stop_writer(root: &Path, point: &str) -> BTreeSet<usize> {
    let ids = stop_child(root, point, "recovery::process_recovery");
    let expected = if point.starts_with("commit-") {
        3 * ROUND
    } else {
        4 * ROUND
    };
    assert_eq!(ids, (0..expected).collect(), "{point}");
    ids
}

fn verify(db: &Store, ids: &BTreeSet<usize>) {
    let mut cells = BTreeMap::new();
    let mut names = BTreeSet::new();
    for &id in ids {
        let t = format!("t{id}");
        let w = format!("w{}", id % WORKERS);
        let n = id as i64 + 1;
        cells.insert(("London".into(), t.clone()), n);
        cells.insert(
            (t.clone(), "London".into()),
            if id % 2 == 0 { n } else { n - 1 },
        );
        cells.insert((t, "Berlin".into()), n);
        cells.insert((w.clone(), "Paris".into()), n);
        let reverse = ("Paris".into(), w);
        if id % (2 * WORKERS) < WORKERS {
            cells.insert(reverse, n);
        } else {
            cells.remove(&reverse);
        }
    }
    for (a, b) in cells.keys() {
        names.insert(a.clone());
        names.insert(b.clone());
    }
    assert_eq!(db.stats().entities, names.len());
    let read = |a: &String, b: &String| cells.get(&(a.clone(), b.clone())).copied().map(Value::Int);
    for a in &names {
        let mut pairs = BTreeMap::new();
        let mut differences = Vec::new();
        for b in &names {
            let values = Mirror {
                forward: read(a, b),
                reverse: read(b, a),
            };
            if values.forward != values.reverse {
                differences.push(Difference {
                    peer: b.clone(),
                    values: values.clone(),
                });
            }
            if values.forward.is_some() || values.reverse.is_some() {
                pairs.insert(b.clone(), values);
            }
        }
        assert_eq!(db.row_and_column(a).unwrap(), pairs);
        assert_eq!(db.verify_diagonal(a).unwrap(), differences);
        assert_eq!(
            db.get(a, a).unwrap(),
            Some(Value::Int(differences.len() as i64))
        );
    }
}

#[test]
fn process_recovery() {
    if let Some(dir) = std::env::var_os("DIAGONAL_TEST_CHILD") {
        writer(
            Path::new(&dir),
            &std::env::var("DIAGONAL_TEST_POINT").unwrap(),
        );
        return;
    }
    for point in POINTS {
        let root =
            std::env::temp_dir().join(format!("diagonal-recovery-{}-{point}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut ids = stop_writer(&root, point);
        let path = root.join("store");
        let db = Store::open_paired(&path, Options::default()).unwrap();
        if point.starts_with("commit-") {
            // An unacknowledged record can survive in full. A completed
            // sync must survive and an unwritten buffer cannot survive.
            let pending = 3 * ROUND;
            let present = db.get("London", &format!("t{pending}")).unwrap().is_some();
            if point == "commit-before-write" {
                assert!(!present);
            }
            if point == "commit-after-sync" {
                assert!(present);
            }
            if present {
                ids.insert(pending);
            }
        }
        verify(&db, &ids);
        commit(&db, 4 * ROUND);
        ids.insert(4 * ROUND);
        db.seal().unwrap();
        db.compact().unwrap();
        drop(db);
        let reopened = Store::open_paired(&path, Options::default()).unwrap();
        verify(&reopened, &ids);
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }
}

fn agent_writer(root: &Path, point: &str) {
    use crate::agents::{Action, AgentBook, Identity};
    let mut book = AgentBook::open(root).unwrap();
    let a = Identity::new("demo", "sales").unwrap();
    let b = Identity::new("demo", "inventory").unwrap();
    let op = |s: &str| {
        Action::try_from(s.split_ascii_whitespace().collect::<Vec<_>>().as_slice()).unwrap()
    };
    let ack = |rev: u64| println!("\nACK {rev}");
    ack(book.register(&a).unwrap());
    ack(book.register(&b).unwrap());
    ack(book
        .apply(&a, "issue", op("EXPECT issue inventory i:100 - exact-v1"))
        .unwrap());
    ack(book
        .apply(&a, "check", op("EXPECT check inventory NULL 10 exact-v1"))
        .unwrap());
    book.seal().unwrap();
    ack(book.apply(&b, "short", op("REPORT issue i:97")).unwrap());
    book.advance("demo", 10).unwrap();
    ack(book.revision(&a).unwrap());
    book.reconcile_access([&a]).unwrap();
    ack(book.revision(&a).unwrap());
    book.seal().unwrap();
    book.reconcile_access([&a, &b]).unwrap();
    ack(book.revision(&a).unwrap());
    ack(book.apply(&b, "late", op("REPORT check NULL")).unwrap());
    let ready = root.join("ready");
    STOP.with(|slot| {
        *slot.borrow_mut() = Some(Stop {
            point: point.to_owned(),
            action: Box::new(move || {
                io::stdout().flush().unwrap();
                fs::write(ready, b"ready").unwrap();
            }),
        })
    });
    if point.starts_with("seal-") {
        book.seal().unwrap();
    } else if point.starts_with("compact-") {
        book.compact().unwrap();
    } else {
        book.apply(&b, "fix", op("CORRECT issue 5 i:100")).unwrap();
    }
    panic!("missed agent checkpoint {point}");
}

#[test]
fn agent_process_recovery() {
    use crate::agents::{Action, AgentBook, Identity, Outcome, Status};
    if let Some(dir) = std::env::var_os("DIAGONAL_TEST_CHILD") {
        agent_writer(
            Path::new(&dir),
            &std::env::var("DIAGONAL_TEST_POINT").unwrap(),
        );
        return;
    }
    let a = Identity::new("demo", "sales").unwrap();
    let b = Identity::new("demo", "inventory").unwrap();
    let op = |s: &str| {
        Action::try_from(s.split_ascii_whitespace().collect::<Vec<_>>().as_slice()).unwrap()
    };
    for point in POINTS {
        let root =
            std::env::temp_dir().join(format!("agent-recovery-{}-{point}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let ids = stop_child(&root, point, "recovery::agent_process_recovery");
        assert_eq!(ids, (1..=9).collect(), "{point}");
        let mut book = AgentBook::open(&root).unwrap();
        let revision = book.revision(&a).unwrap();
        match point {
            "commit-after-sync" => assert_eq!(revision, 10),
            "commit-before-sync" => assert!([9, 10].contains(&revision)),
            _ => assert_eq!(revision, 9),
        }
        assert_eq!(book.resolve(&a, "sales"), Ok(1));
        assert_eq!(book.resolve(&a, "inventory"), Ok(2));
        assert_eq!(book.access_at(&b, 1), Ok(None));
        assert_eq!(book.access_at(&b, 2), Ok(Some(true)));
        assert_eq!(
            book.contract_at(&a, "issue", 3).unwrap().expected,
            Outcome::Integer(100)
        );
        assert_eq!(
            book.contract_at(&a, "check", 4).unwrap().status,
            Status::Pending
        );
        assert_eq!(
            book.contract_at(&a, "issue", 5).unwrap().reported,
            Some(Outcome::Integer(97))
        );
        assert_eq!(
            book.contract_at(&a, "check", 6).unwrap().status,
            Status::Overdue
        );
        assert_eq!(book.at(&a, 6).unwrap().contracts.len(), 2);
        assert_eq!(book.access_at(&b, 7), Ok(Some(false)));
        assert_eq!(book.at(&b, 7), Err("ACCESS"));
        assert_eq!(book.access_at(&b, 8), Ok(Some(true)));
        assert_eq!(book.changes_since(&b, 6), Err("RESYNC"));
        assert_eq!(
            book.contract_at(&b, "check", 9).unwrap().status,
            Status::Resolved
        );
        assert_eq!(book.verify(&a).unwrap(), book.verify(&b).unwrap());
        assert_eq!(
            book.verify(&a).unwrap().contracts.len(),
            usize::from(revision == 9)
        );
        assert_eq!(book.apply(&b, "short", op("REPORT issue i:97")), Ok(5));
        assert_eq!(book.apply(&b, "fix", op("CORRECT issue 5 i:100")), Ok(10));
        book.seal().unwrap();
        book.compact().unwrap();
        drop(book);
        let book = AgentBook::open(&root).unwrap();
        assert_eq!(book.at(&a, 6).unwrap().contracts.len(), 2);
        assert_eq!(book.at(&b, 7), Err("ACCESS"));
        assert_eq!(book.at(&b, 10).unwrap(), book.verify(&a).unwrap());
        assert!(book.verify(&b).unwrap().contracts.is_empty());
        drop(book);
        fs::remove_dir_all(&root).unwrap();
    }
}
