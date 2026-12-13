//! Many threads on one store: writers to the same entity, readers during
//! writes, seals during writes, and recovery of what they committed.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use diagonal_store::{Durability, EntityView, Options, Placement, Store, Tx, Value};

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
fn snapshot(db: &Store, entities: usize) -> BTreeMap<String, EntityView> {
    (0..entities)
        .map(|e| format!("e/{e}"))
        .chain(["hot".to_string()])
        .filter_map(|name| db.row(&name).map(|v| (name, v)))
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
        for placement in [Placement::Diagonal, Placement::ByRow, Placement::Banded(2)] {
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
                                    .set(&format!("e/{}", t * per + i), &format!("w/{t}"), true);
                                db.commit(tx).unwrap();
                            }
                        });
                    }
                });
                let hot = db.row("hot").unwrap();
                for t in 0..THREADS {
                    assert_eq!(
                        hot.fields.get(&format!("t{t}")),
                        Some(&Value::Int(per as i64 - 1)),
                        "{durability:?} {placement}"
                    );
                    assert_eq!(db.column(&format!("w/{t}")).unwrap().len(), per);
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
        Placement::PairHash,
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
                        let values: Vec<&Value> =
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

#[test]
fn concurrent_updates_share_a_counter_and_publish_whole_pairs() {
    let dir = TempDir::new("paired");
    let o = opts(Placement::Diagonal, Durability::Write);
    let db = Store::open_paired(&dir.0, o).unwrap();
    let mut tx = Tx::new();
    for t in 0..THREADS {
        tx.set("hub", &format!("left{t}"), 1)
            .set("hub", &format!("right{t}"), 1)
            .set(&format!("right{t}"), "hub", 1);
    }
    db.commit(tx).unwrap();
    thread::scope(|s| {
        for t in 0..THREADS {
            let db = &db;
            s.spawn(move || {
                let l = format!("left{t}");
                let r = format!("right{t}");
                for i in 0..100 {
                    let mut tx = Tx::new();
                    let (a, b) = if i % 2 == 0 { (&l, &r) } else { (&r, &l) };
                    tx.set(a, "hub", 1).remove(b, "hub");
                    db.commit(tx).unwrap();
                }
            });
        }
        for i in 0..100 {
            if i % 25 == 0 {
                db.seal().unwrap();
            }
            let diffs = db.verify_diagonal("hub").unwrap();
            assert_eq!(diffs.len(), THREADS);
            for d in diffs {
                assert_eq!(d.values.forward, Some(1.into()));
                assert_eq!(d.values.reverse, None);
            }
        }
    });
    thread::scope(|s| {
        for t in 0..THREADS {
            let db = &db;
            s.spawn(move || {
                for i in 0..50 {
                    let mut tx = Tx::new();
                    tx.set("hub", &format!("peer{t}-{i}"), i);
                    db.commit(tx).unwrap();
                }
            });
        }
    });
    drop(db);
    let db = Store::open_paired(&dir.0, o).unwrap();
    assert_eq!(
        db.get("hub", "hub").unwrap(),
        Some(Value::Int((THREADS * 51) as i64))
    );
    assert_eq!(db.diagonal("hub").unwrap().len(), THREADS * 51);
}

/// Opposite writers race on the same pair while two pairs share a counter.
/// Each worker owns just one direction, so the final state is deterministic.
#[test]
fn opposing_writers_preserve_both_reports_and_recover_the_index() {
    for (placement, lanes) in [
        (Placement::Diagonal, 7),
        (Placement::Diagonal, 8),
        (Placement::PairHash, 8),
        (Placement::ByRow, 8),
        (Placement::Banded(2), 8),
    ] {
        let dir = TempDir::new(&format!("opposing-{placement}-{lanes}"));
        let o = Options {
            lanes,
            ..opts(placement, Durability::Write)
        };
        let db = Store::open_paired(&dir.0, o).unwrap();
        let mut tx = Tx::new();
        for peer in ["left", "right"] {
            tx.set("hub", peer, 0).set(peer, "hub", 0);
        }
        db.commit(tx).unwrap();
        db.seal().unwrap();

        let start = std::sync::Barrier::new(THREADS + 1);
        thread::scope(|s| {
            for (from, to, offset) in [
                ("hub", "left", 0),
                ("left", "hub", 0),
                ("hub", "right", 0),
                ("right", "hub", 1),
            ] {
                let (db, start) = (&db, &start);
                s.spawn(move || {
                    start.wait();
                    for i in 1..=256_i64 {
                        let mut tx = Tx::new();
                        if i % 5 == 0 {
                            tx.remove(from, to);
                        } else {
                            tx.set(from, to, i + offset);
                        }
                        db.commit(tx).unwrap();
                        if i % 16 == 0 {
                            assert_eq!(
                                db.get(from, to).unwrap(),
                                (i % 5 != 0).then(|| (i + offset).into())
                            );
                        }
                    }
                });
            }
            start.wait();
            for i in 0..64 {
                db.verify_diagonal("hub").unwrap();
                if i == 32 {
                    db.seal().unwrap();
                }
            }
        });
        let check = |db: &Store| {
            let diffs = db.verify_diagonal("hub").unwrap();
            assert_eq!(diffs.len(), 1);
            assert_eq!(diffs[0].peer, "right");
            assert_eq!(diffs[0].values.forward, Some(256.into()));
            assert_eq!(diffs[0].values.reverse, Some(257.into()));
            assert_eq!(db.get("hub", "left").unwrap(), Some(256.into()));
            assert!(db.verify_diagonal("left").unwrap().is_empty());
            assert_eq!(db.verify_diagonal("right").unwrap().len(), 1);
        };
        check(&db);
        drop(db);
        check(&Store::open_paired(&dir.0, o).unwrap());
    }
}

/// Odd commits disagree on every pair. Even commits agree on every pair.
/// The two axes must never expose different generations, even across a seal.
#[test]
fn paired_reads_never_mix_generations() {
    for placement in [
        Placement::Diagonal,
        Placement::ByRow,
        Placement::Banded(2),
        Placement::PairHash,
    ] {
        let dir = TempDir::new(&format!("generation-{placement}"));
        let db = Store::open_paired(&dir.0, opts(placement, Durability::Buffer)).unwrap();
        let peers: Vec<_> = (0..24).map(|i| format!("peer{i:02}")).collect();
        let write_generation = |generation: i64| {
            let mut tx = Tx::new();
            for peer in &peers {
                tx.set("hub", peer, generation).set(
                    peer,
                    "hub",
                    if generation % 2 == 0 {
                        generation
                    } else {
                        -generation
                    },
                );
            }
            db.commit(tx).unwrap();
        };
        write_generation(1);
        let start = std::sync::Barrier::new(2);
        thread::scope(|s| {
            s.spawn(|| {
                start.wait();
                for i in 2..=161 {
                    write_generation(i);
                    if i % 32 == 0 {
                        db.seal().unwrap();
                    }
                }
            });
            start.wait();
            for _ in 0..100 {
                let pairs = db.row_and_column("hub").unwrap();
                assert_eq!(pairs.len(), peers.len());
                let Some(Value::Int(n)) = pairs[&peers[0]].forward else {
                    panic!("missing report")
                };
                for pair in pairs.values() {
                    assert_eq!(pair.forward, Some(Value::Int(n)));
                    assert_eq!(
                        pair.reverse,
                        Some(Value::Int(if n % 2 == 0 { n } else { -n }))
                    );
                }
                // Independent queries may see different whole commits.
                for diffs in [
                    db.scan_differences("hub").unwrap(),
                    db.verify_diagonal("hub").unwrap(),
                ] {
                    if diffs.is_empty() {
                        continue;
                    }
                    assert_eq!(diffs.len(), peers.len());
                    let Some(Value::Int(n)) = diffs[0].values.forward else {
                        panic!("missing forward value")
                    };
                    assert_eq!(n % 2, 1);
                    for (peer, d) in peers.iter().zip(diffs) {
                        assert_eq!(peer, &d.peer);
                        assert_eq!(d.values.forward, Some(Value::Int(n)));
                        assert_eq!(d.values.reverse, Some(Value::Int(-n)));
                    }
                }
            }
        });
        db.compact().unwrap();
        assert_eq!(db.verify_diagonal("hub").unwrap().len(), peers.len());
    }
}
