//! Many threads on one store: writers to the same entity, readers during
//! writes, seals during writes, and recovery of what they committed.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use diagonal_store::{Durability, Json, Options, Placement, Store, Tx, Value};

const THREADS: usize = 4;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let p = std::env::temp_dir().join(format!("diagonaldb-c-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn opts(placement: Placement, durability: Durability) -> Options {
    Options {
        lanes: 8,
        placement,
        seal_threshold: usize::MAX,
        log_limit: u64::MAX,
        max_tiles: 4,
        durability,
    }
}

/// Every entity's whole row, for comparing two stores.
fn snapshot(db: &Store, entities: usize) -> BTreeMap<String, Json> {
    (0..entities)
        .map(|e| format!("e/{e}"))
        .chain(["hot".to_string()])
        .filter_map(|name| db.row(&name).map(|v| (name, v.to_json())))
        .collect()
}

#[test]
fn the_store_is_shared_between_threads() {
    fn shared<T: Send + Sync>() {}
    shared::<Store>();
}

/// Threads write their own entities and their own fields of one shared
/// entity; everything is there afterwards, and again after a reopen.
#[test]
fn concurrent_writers_lose_nothing() {
    for durability in [Durability::Sync, Durability::Write, Durability::Buffer] {
        for placement in [Placement::Diagonal, Placement::ByRow, Placement::Shapes(1)] {
            let dir = TempDir::new(&format!("writers-{durability:?}-{placement}"));
            let o = opts(placement, durability);
            let per = if durability == Durability::Sync {
                40
            } else {
                300
            };
            let before = {
                let db = Store::open(&dir.0, o).unwrap();
                thread::scope(|s| {
                    for t in 0..THREADS {
                        let db = &db;
                        s.spawn(move || {
                            for i in 0..per {
                                let mut tx = Tx::new();
                                tx.set(&format!("e/{}", t * per + i), "n", i as i64)
                                    .set("hot", &format!("t{t}"), i as i64)
                                    .link(&format!("e/{}", t * per + i), "by", &format!("w/{t}"));
                                db.commit(tx).unwrap();
                            }
                        });
                    }
                });
                let hot = db.row("hot").unwrap();
                for t in 0..THREADS {
                    assert_eq!(
                        hot.fields.get(&format!("t{t}")),
                        Some(&Json::from(Value::Int(per as i64 - 1))),
                        "{durability:?} {placement}"
                    );
                    assert_eq!(db.in_edges(&format!("w/{t}"), "by").len(), per);
                }
                assert_eq!(db.aggregate("n").unwrap().count as usize, THREADS * per);
                snapshot(&db, THREADS * per)
            };
            let db = Store::open(&dir.0, o).unwrap();
            assert_eq!(
                snapshot(&db, THREADS * per),
                before,
                "{durability:?} {placement}"
            );
        }
    }
}

/// Each transaction writes the same number to eight fields of one entity,
/// which the diagonal puts on eight lanes. A row read must never see some
/// fields from one transaction and some from another.
#[test]
fn a_reader_never_sees_half_a_transaction() {
    for placement in [
        Placement::Diagonal,
        Placement::Banded(4),
        Placement::Shapes(2),
    ] {
        let dir = TempDir::new(&format!("atomic-{placement}"));
        let db = Store::open(&dir.0, opts(placement, Durability::Buffer)).unwrap();
        let fields: Vec<String> = (0..8).map(|f| format!("f{f}")).collect();
        let done = AtomicBool::new(false);
        thread::scope(|s| {
            let (db, fields, done) = (&db, &fields, &done);
            s.spawn(move || {
                for i in 0..3000i64 {
                    let mut tx = Tx::new();
                    for f in fields {
                        tx.set("hot", f, i);
                    }
                    db.commit(tx).unwrap();
                }
                done.store(true, Ordering::Release);
            });
            for _ in 0..3 {
                s.spawn(move || {
                    let mut seen = 0;
                    while !done.load(Ordering::Acquire) {
                        let Some(view) = db.row("hot") else { continue };
                        let values: Vec<&Json> =
                            fields.iter().filter_map(|f| view.fields.get(f)).collect();
                        assert_eq!(values.len(), fields.len(), "{placement}");
                        assert!(
                            values.windows(2).all(|w| w[0] == w[1]),
                            "{placement}: torn read {values:?}"
                        );
                        seen += 1;
                    }
                    assert!(seen > 0);
                });
            }
        });
    }
}

/// Writers replace a field with a scalar or with a document under the same
/// path at the same time. A field is never both a scalar and a parent.
#[test]
fn concurrent_documents_stay_well_formed() {
    for placement in [Placement::Diagonal, Placement::Shapes(1)] {
        let dir = TempDir::new(&format!("docs-{placement}"));
        let db = Store::open(&dir.0, opts(placement, Durability::Write)).unwrap();
        let done = AtomicBool::new(false);
        thread::scope(|s| {
            let (db, done) = (&db, &done);
            let writers: Vec<_> = (0..3)
                .map(|t| {
                    s.spawn(move || {
                        for i in 0..800i64 {
                            let mut tx = Tx::new();
                            match (i + t) % 3 {
                                0 => tx.set("e", "p", i),
                                1 => tx.set("e", "p.x", i),
                                _ => tx.set_doc(
                                    "e",
                                    "p",
                                    Json::parse(&format!(r#"{{"y":{i},"z":[{i}]}}"#)).unwrap(),
                                ),
                            };
                            db.commit(tx).unwrap();
                        }
                    })
                })
                .collect();
            s.spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if let Some(view) = db.row("e") {
                        check_p(view.fields.get("p"), placement);
                    }
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
        });
        check_p(db.row("e").unwrap().fields.get("p"), placement);
        let scalar = db.get("e", "p").unwrap().is_some();
        let children = ["p.x", "p.y", "p.z[0]"]
            .iter()
            .any(|p| db.get("e", p).unwrap().is_some());
        assert!(
            scalar != children,
            "{placement}: scalar {scalar}, children {children}"
        );
    }
}

/// `p` is a number, or an object of `x` (set alone) and of `y` and `z`
/// (set together by one document, so always with the same number).
fn check_p(p: Option<&Json>, placement: Placement) {
    let ok = match p {
        Some(Json::Int(_)) => true,
        Some(Json::Object(m)) => {
            let doc = match (m.get("y"), m.get("z")) {
                (Some(Json::Int(y)), Some(Json::Array(z))) => z == &[Json::Int(*y)],
                (None, None) => true,
                _ => false,
            };
            let x = m.get("x").is_none_or(|x| matches!(x, Json::Int(_)));
            !m.is_empty() && doc && x && m.keys().all(|k| ["x", "y", "z"].contains(&k.as_str()))
        }
        _ => false,
    };
    assert!(ok, "{placement}: p = {p:?}");
}

/// Seals and compactions while threads write, read rows and scan columns.
#[test]
fn seals_while_writing_and_scanning() {
    let dir = TempDir::new("seals");
    let mut o = opts(Placement::Diagonal, Durability::Buffer);
    o.seal_threshold = 500;
    o.max_tiles = 2;
    let per = 1500;
    let before = {
        let db = Store::open(&dir.0, o).unwrap();
        let done = AtomicBool::new(false);
        thread::scope(|s| {
            let (db, done) = (&db, &done);
            let writers: Vec<_> = (0..THREADS)
                .map(|t| {
                    s.spawn(move || {
                        for i in 0..per {
                            let mut tx = Tx::new();
                            tx.set(&format!("e/{}", t * per + i), "n", 1).set(
                                "hot",
                                &format!("t{t}"),
                                i as i64,
                            );
                            db.commit(tx).unwrap();
                        }
                    })
                })
                .collect();
            s.spawn(move || {
                let mut last = 0;
                while !done.load(Ordering::Acquire) {
                    let count = db.aggregate("n").unwrap().count;
                    assert!(count >= last, "a scan went back in time");
                    last = count;
                    assert!(db.row("hot").is_some() || last == 0);
                }
            });
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
        });
        assert_eq!(db.aggregate("n").unwrap().count as usize, THREADS * per);
        assert!(db.stats().lanes.iter().all(|l| l.tiles <= 2));
        snapshot(&db, THREADS * per)
    };
    let db = Store::open(&dir.0, o).unwrap();
    assert_eq!(snapshot(&db, THREADS * per), before);
}

/// Rewriting the same cells grows the log, not the memtables: the log limit
/// seals anyway.
#[test]
fn the_log_limit_seals_hot_overwrites() {
    let dir = TempDir::new("loglimit");
    let mut o = opts(Placement::Diagonal, Durability::Buffer);
    o.log_limit = 32 * 1024;
    let db = Store::open(&dir.0, o).unwrap();
    for i in 0..5000i64 {
        let mut tx = Tx::new();
        tx.set("hot", "count", i);
        db.commit(tx).unwrap();
    }
    let stats = db.stats();
    assert!(stats.wal_bytes < 32 * 1024);
    assert!(stats.lanes.iter().map(|l| l.tiles).sum::<usize>() >= 1);
    assert_eq!(db.get("hot", "count").unwrap(), Some(Value::Int(4999)));
    drop(db);
    let db = Store::open(&dir.0, o).unwrap();
    assert_eq!(db.get("hot", "count").unwrap(), Some(Value::Int(4999)));
}

/// A buffered log reaches the file on `flush` and on drop, not on commit.
#[test]
fn a_buffered_log_is_written_on_flush_and_drop() {
    let dir = TempDir::new("buffer");
    let wal = dir.0.join("wal-0000000001.log");
    let o = opts(Placement::Diagonal, Durability::Buffer);
    let db = Store::open(&dir.0, o).unwrap();
    let mut tx = Tx::new();
    tx.set("a", "x", 1);
    db.commit(tx).unwrap();
    assert_eq!(fs::metadata(&wal).unwrap().len(), 0);
    db.flush().unwrap();
    let flushed = fs::metadata(&wal).unwrap().len();
    assert!(flushed > 0);
    let mut tx = Tx::new();
    tx.set("b", "x", 2);
    db.commit(tx).unwrap();
    drop(db);
    assert!(fs::metadata(&wal).unwrap().len() > flushed);
    let db = Store::open(&dir.0, o).unwrap();
    assert_eq!(db.get("b", "x").unwrap(), Some(Value::Int(2)));
}

/// Writers move money between accounts, each writer among its own, so the
/// total never changes. Every scan, taken while transfers, seals and
/// compactions run, must see that total: a scan is one snapshot across all
/// lanes. Each writer reads its balances back right after committing, so
/// it also checks that a commit is visible once it returns.
#[test]
fn scans_are_snapshots_across_lanes() {
    const ACCOUNTS: usize = 64;
    const START: i64 = 1000;
    let dir = TempDir::new("snapshot-scans");
    let mut o = opts(Placement::Diagonal, Durability::Write);
    o.seal_threshold = 40;
    o.max_tiles = 3;
    let db = Store::open(&dir.0, o).unwrap();
    let mut tx = Tx::new();
    for a in 0..ACCOUNTS {
        tx.set(&format!("acct/{a}"), "balance", START);
    }
    db.commit(tx).unwrap();
    let total = (ACCOUNTS as i64 * START) as f64;
    let stop = AtomicBool::new(false);
    thread::scope(|s| {
        let writers: Vec<_> = (0..THREADS)
            .map(|t| {
                let db = &db;
                s.spawn(move || {
                    let per = ACCOUNTS / THREADS;
                    let own: Vec<String> = (t * per..(t + 1) * per)
                        .map(|a| format!("acct/{a}"))
                        .collect();
                    let mut seed = t as u64 + 1;
                    for i in 0..1500 {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        let from = &own[(seed >> 33) as usize % per];
                        let to = &own[(seed >> 13) as usize % per];
                        if from == to {
                            continue;
                        }
                        let fb = db.get(from, "balance").unwrap().unwrap().as_f64().unwrap() as i64;
                        let tb = db.get(to, "balance").unwrap().unwrap().as_f64().unwrap() as i64;
                        let amount = (i % 7) as i64 + 1;
                        let mut tx = Tx::new();
                        tx.set(from, "balance", fb - amount)
                            .set(to, "balance", tb + amount);
                        db.commit(tx).unwrap();
                        assert_eq!(
                            db.get(from, "balance").unwrap(),
                            Some(Value::Int(fb - amount)),
                            "a commit is visible when it returns"
                        );
                    }
                })
            })
            .collect();
        let readers: Vec<_> = (0..2)
            .map(|r| {
                let (db, stop) = (&db, &stop);
                s.spawn(move || {
                    let mut scans = 0;
                    while !stop.load(Ordering::Relaxed) {
                        let a = db.aggregate("balance").unwrap();
                        assert_eq!(a.count, ACCOUNTS as u64);
                        assert_eq!(a.sum, total, "aggregate saw part of a transfer");
                        if r == 1 {
                            let col = db.column("balance").unwrap();
                            let sum: f64 = col.iter().map(|(_, v)| v.as_f64().unwrap()).sum();
                            assert_eq!(sum, total, "column saw part of a transfer");
                        }
                        scans += 1;
                    }
                    scans
                })
            })
            .collect();
        let maint = {
            let (db, stop) = (&db, &stop);
            s.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    db.seal().unwrap();
                    db.compact().unwrap();
                    thread::yield_now();
                }
            })
        };
        // Writers finish first; then stop the readers and the sealer.
        for w in writers {
            w.join().unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            assert!(r.join().unwrap() > 0);
        }
        maint.join().unwrap();
    });
    let a = db.aggregate("balance").unwrap();
    assert_eq!(a.sum, total);
    drop(db);
    let db = Store::open(&dir.0, o).unwrap();
    assert_eq!(db.aggregate("balance").unwrap().sum, total);
}
