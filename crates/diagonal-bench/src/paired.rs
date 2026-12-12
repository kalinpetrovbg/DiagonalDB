//! Measure the same reconciliation task with and without a maintained index.
//! No writers run during queries, so the two plain reads see the same data.
use std::hint::black_box;
use std::time::Instant;

use diagonal_store::{Difference, Durability, Mirror, Options, Placement, Store, Tx, Value};

use crate::engine::{disk_bytes, BenchDir};
use crate::workload::percentile;

/// Sparse full outer join of a row and a column. Preserve one-sided values.
fn scan(db: &Store, name: &str) -> Vec<Difference> {
    let mut row = db.row(name).map(|r| r.fields).unwrap_or_default();
    row.remove(name);
    let mut diffs = Vec::new();
    for (peer, reverse) in db.column(name).unwrap() {
        if peer == name {
            continue;
        }
        let forward = row.remove(&peer);
        if forward.as_ref() != Some(&reverse) {
            diffs.push(Difference {
                peer,
                values: Mirror {
                    forward,
                    reverse: Some(reverse),
                },
            });
        }
    }
    diffs.extend(row.into_iter().map(|(peer, v)| Difference {
        peer,
        values: Mirror {
            forward: Some(v),
            reverse: None,
        },
    }));
    diffs.sort_unstable_by(|a, b| a.peer.cmp(&b.peer));
    diffs
}

fn latency(n: usize, mut f: impl FnMut(usize)) -> (f64, f64) {
    let mut samples = Vec::with_capacity(n);
    for i in 0..n {
        let start = Instant::now();
        f(i);
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    (
        percentile(&mut samples, 50.0),
        percentile(&mut samples, 99.0),
    )
}

fn measure(hubs: &[String], peers: &[String], every: usize, placement: Placement, indexed: bool) {
    let dir = BenchDir::new();
    let opts = Options {
        lanes: 8,
        placement,
        durability: Durability::Write,
        seal_threshold: usize::MAX,
        log_limit: u64::MAX,
        ..Options::default()
    };
    let open = || {
        if indexed {
            Store::open_paired(&dir.0, opts)
        } else {
            Store::open(&dir.0, opts)
        }
        .unwrap()
    };
    let db = open();
    let mismatch = |j: usize| every != 0 && j.is_multiple_of(every);
    for hub in hubs {
        let mut tx = Tx::new();
        for (j, peer) in peers.iter().enumerate() {
            tx.set(hub, peer, 0).set(peer, hub, i64::from(mismatch(j)));
        }
        db.commit(tx).unwrap();
    }
    db.seal().unwrap();
    drop(db);
    let bytes = disk_bytes(&dir.0);
    let db = open();
    let query = |hub: &str| {
        if indexed {
            db.diagonal(hub).unwrap()
        } else {
            scan(&db, hub)
        }
    };
    let check = |hub: &str| {
        let result = query(hub);
        if indexed {
            assert_eq!(
                db.get(hub, hub).unwrap(),
                Some(Value::Int(result.len() as i64))
            );
            assert_eq!(result, scan(&db, hub));
        }
        result.len()
    };
    let differences = (0..peers.len()).filter(|&j| mismatch(j)).count();
    for hub in hubs {
        assert_eq!(check(hub), differences);
    }
    let (read50, read99) = latency(hubs.len() * 16, |i| {
        black_box(query(&hubs[i % hubs.len()]));
    });
    // Toggle each selected pair twice, alternating a mismatch and a repair.
    // These are single-cell commits in every configuration.
    let (write50, write99) = latency(hubs.len() * 128, |i| {
        let hub = &hubs[(i / 2) % hubs.len()];
        let j = (i / (2 * hubs.len())) * 31 % peers.len();
        let mut tx = Tx::new();
        tx.set(&peers[j], hub, i64::from(mismatch(j) ^ i.is_multiple_of(2)));
        db.commit(tx).unwrap();
    });
    for hub in hubs {
        assert_eq!(check(hub), differences);
    }
    let query = if indexed { "index" } else { "scan" };
    println!("| {differences} | {placement} | {query} | {read50:.2} | {read99:.2} | {write50:.2} | {write99:.2} | {bytes} |");
}

pub fn run(scale: usize) {
    let (count, width) = if scale > 1 { (8, 2048) } else { (24, 8192) };
    let hubs: Vec<_> = (0..count).map(|i| format!("h{i:03}")).collect();
    let peers: Vec<_> = (0..width).map(|i| format!("p{i:05}")).collect();
    println!(
        "# Reconcile {count} rows with {width} peers each, 8 lanes, WAL writes without fsync\n"
    );
    println!("| differences/row | placement | query | read p50 µs | read p99 µs | write p50 µs | write p99 µs | sealed bytes |");
    println!("|---:|---|---|---:|---:|---:|---:|---:|");
    for every in [0, 100, 1] {
        for (placement, indexed) in [
            (Placement::ByRow, false),
            (Placement::Diagonal, false),
            (Placement::ByRow, true),
            (Placement::PairHash, true),
            (Placement::Diagonal, true),
        ] {
            measure(&hubs, &peers, every, placement, indexed);
        }
    }
}
