//! One set of paired reports, first with recent edits, then sealed into
//! multiple tiles, then compacted and reopened. All three methods must agree
//! with a model built from the input before any timing starts.
use std::hint::black_box;

use diagonal_store::{Difference, Durability, Mirror, Options, Store, Tx, Value};

use crate::engine::BenchDir;
use crate::paired::{latency, ranks};

const HUBS: usize = 4;
const LEVELS: [usize; 12] = [0, 1, 10, 50, 65, 70, 75, 80, 85, 90, 95, 100];

struct Row {
    name: String,
    expected: Vec<Difference>,
}

fn reports(tx: &mut Tx, hub: &str, peer: &str, a: Option<i64>, b: Option<i64>) {
    for (from, to, value) in [(hub, peer, a), (peer, hub, b)] {
        match value {
            Some(v) => tx.set(from, to, v),
            None => tx.remove(from, to),
        };
    }
}

fn load(db: &Store, run: usize, width: usize, k: usize) -> Vec<Row> {
    let mut edits = Tx::new();
    let mut rows = Vec::new();
    for h in 0..HUBS {
        let name = format!("h{h}");
        let mut initial = Tx::new();
        let mut expected = Vec::new();
        // Trial 1 uses complete pairs. Hold out three independent seeds
        // with absent reports in both directions. The rule sees neither
        // the generator width nor these ranks.
        for (i, rank) in ranks(width, 31 + run, h).into_iter().enumerate() {
            let peer = format!("p{i:05}");
            let v = i as i64;
            let (a, b) = if rank >= k {
                (Some(v), Some(v))
            } else if run > 1 && rank % 8 == 0 {
                (None, Some(v))
            } else if run > 1 && rank % 8 == 1 {
                (Some(v), None)
            } else {
                (Some(v), Some(v + 1))
            };
            // Toggle agreement for a quarter of the coordinates before
            // restoring the intended reports in a second transaction.
            if i % 4 == 0 {
                reports(
                    &mut initial,
                    &name,
                    &peer,
                    Some(v),
                    Some(v + i64::from(a == b)),
                );
                reports(&mut edits, &name, &peer, a, b);
            } else {
                reports(&mut initial, &name, &peer, a, b);
            }
            if a != b {
                expected.push(Difference {
                    peer,
                    values: Mirror {
                        forward: a.map(Value::Int),
                        reverse: b.map(Value::Int),
                    },
                });
            }
        }
        assert_eq!(expected.len(), k);
        db.commit(initial).unwrap();
        rows.push(Row { name, expected });
    }
    db.seal().unwrap();
    db.commit(edits).unwrap();
    rows
}

#[derive(Clone, Copy)]
enum Method {
    Index,
    Scan,
    Policy,
}

impl Method {
    fn read(self, db: &Store, name: &str) -> (bool, Vec<Difference>) {
        match self {
            Self::Index => (false, db.diagonal(name).unwrap()),
            Self::Scan => (true, db.scan_differences(name).unwrap()),
            Self::Policy => db.benchmark_diagonal(name).unwrap(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Scan => "scan",
            Self::Policy => "policy",
        }
    }
}

fn measure(db: &Store, rows: &[Row], state: &str, run: usize, width: usize, reads: usize) {
    let k = rows[0].expected.len();
    let mut methods = [Method::Index, Method::Scan, Method::Policy];
    methods.rotate_left((run - 1) % 3);
    for row in rows {
        assert_eq!(db.verify_diagonal(&row.name).unwrap(), row.expected);
    }
    for method in methods {
        let mut scans = 0;
        for row in rows {
            let (scan, result) = method.read(db, &row.name);
            assert_eq!(result, row.expected);
            scans += usize::from(scan);
        }
        let (p50, p99) = latency(reads, |i| {
            black_box(method.read(db, &rows[i % rows.len()].name));
        });
        let split = if run == 1 { "complete" } else { "held_out" };
        let label = method.label();
        println!(
            "{run},{split},{state},{HUBS},{width},{k},{label},{scans},{reads},{p50:.3},{p99:.3}"
        );
    }
}

fn trial(run: usize, width: usize, k: usize, reads: usize) {
    let dir = BenchDir::new();
    let opts = Options {
        durability: Durability::Write,
        ..Options::default()
    };
    let open = || Store::open_paired(&dir.0, opts).unwrap();
    let db = open();
    let rows = load(&db, run, width, k);
    measure(&db, &rows, "recent", run, width, reads);
    db.seal().unwrap();
    measure(&db, &rows, "layered", run, width, reads);
    db.compact().unwrap();
    drop(db);
    measure(&open(), &rows, "compact", run, width, reads);
}

pub fn run(quick: bool) {
    let (runs, widths, levels, reads): (_, &[_], &[_], _) = if quick {
        (2, &[4, 128, 2048], &[0, 1, 75, 95], 8)
    } else {
        (4, &[4, 9, 18, 128, 2048, 8192], &LEVELS, 128)
    };
    println!("run,sample,state,hubs,peers,differences,method,scanned_hubs,reads,p50_us,p99_us");
    for run in 1..=runs {
        for &width in widths {
            let mut last = None;
            for &pct in levels {
                let k = (width * pct + 50) / 100;
                if last != Some(k) {
                    trial(run, width, k, reads);
                    last = Some(k);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_handles_a_sparse_catalog_and_one_sided_edits() {
        let dir = BenchDir::new();
        let db = Store::open_paired(&dir.0, Options::default()).unwrap();
        assert_eq!(db.benchmark_diagonal("absent").unwrap(), (false, vec![]));
        let rows = load(&db, 2, 1280, 1027);
        let row = &rows[0];
        let check = |scan| {
            let (used_scan, actual) = db.benchmark_diagonal(&row.name).unwrap();
            assert_eq!(actual, row.expected);
            assert_eq!(used_scan, scan);
        };
        check(true);
        // Unrelated names can only reduce the density lower bound.
        let mut tx = Tx::new();
        tx.set("other", "unrelated", 7);
        db.commit(tx).unwrap();
        check(false);
        db.compact().unwrap();
        check(false);
    }

    #[test]
    fn corrected_and_compacted_queries_agree_with_the_input() {
        for k in [0, 1, 18] {
            trial(2, 18, k, 4);
        }
    }
}
