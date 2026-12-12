//! Measure storage and query costs for a table with four scalar columns.

use std::fs;
use std::path::Path;
use std::time::Instant;

use diagonal_store::{Durability, Options, Placement, Store, Tx};

use crate::workload::{percentile, Rng};
use crate::{dur, rate};

const PLANS: [&str; 4] = ["free", "basic", "pro", "enterprise"];

/// Own only a directory this process successfully created for this run.
pub(crate) struct BenchDir(pub std::path::PathBuf);

impl BenchDir {
    pub fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("diagonaldb-bench-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).expect("create fresh benchmark directory");
        Self(path)
    }
}

impl Drop for BenchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn disk_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => disk_bytes(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}

pub(crate) struct Customer {
    pub id: String,
    pub name: String,
    pub plan: &'static str,
    pub balance: i64,
    pub active: bool,
}

pub(crate) fn generate(customers: usize) -> Vec<Customer> {
    let mut rng = Rng::new(5);
    (0..customers)
        .map(|c| Customer {
            id: format!("customer/{c}"),
            name: format!("Customer {c}"),
            plan: PLANS[rng.below(PLANS.len())],
            balance: rng.below(10_000) as i64,
            active: rng.below(4) != 0,
        })
        .collect()
}

/// Loads the data set, one transaction per 1000 customers.
pub(crate) fn load(db: &Store, data: &[Customer]) {
    for chunk in data.chunks(1000) {
        let mut tx = Tx::new();
        for c in chunk {
            let id = c.id.as_str();
            tx.set(id, "name", c.name.clone())
                .set(id, "plan", c.plan)
                .set(id, "balance", c.balance)
                .set(id, "active", c.active);
        }
        db.commit(tx).expect("commit");
    }
}

pub(crate) fn time_each(n: usize, mut f: impl FnMut(usize)) -> (f64, f64) {
    let mut lat = Vec::with_capacity(n);
    let start = Instant::now();
    for i in 0..n {
        let t = Instant::now();
        f(i);
        lat.push(t.elapsed().as_secs_f64() * 1e6);
    }
    let total = start.elapsed().as_secs_f64();
    (n as f64 / total, percentile(&mut lat, 99.0))
}

pub fn run(scale: usize) {
    let customers = 100_000 / scale;
    let lanes = 16;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("## Scalar table\n\n{customers} customers, 4 columns, {lanes} lanes, {threads} threads. WAL writes without fsync.\n");
    let mut storage = vec![
        "| placement | row read fan-out | cells | ingest (cells) | seal + compact | disk / cell | lane imbalance | reopen |".to_string(),
        "|---|---|---|---|---|---|---|---|".to_string(),
    ];
    let mut reads = vec![
        format!(
            "| placement | row | row p99 | row ({threads} threads) | get | aggregate(balance) |"
        ),
        "|---|---|---|---|---|---|".to_string(),
    ];
    let data = generate(customers);
    for placement in [Placement::ByRow, Placement::Diagonal, Placement::Banded(4)] {
        let dir = BenchDir::new();
        let opts = Options {
            lanes,
            placement,
            seal_threshold: 1 << 20,
            log_limit: 64 << 20,
            max_tiles: 8,
            durability: Durability::Write,
        };
        let db = Store::open(&dir.0, opts).expect("open");
        let t = Instant::now();
        load(&db, &data);
        let ingest = t.elapsed().as_secs_f64();
        let t = Instant::now();
        db.seal().expect("seal");
        db.compact().expect("compact");
        let sealing = t.elapsed().as_secs_f64();
        let stats = db.stats();
        let cells = stats.cells();
        let bytes = disk_bytes(&dir.0);
        drop(db);

        let t = Instant::now();
        let db = Store::open(&dir.0, opts).expect("reopen");
        let reopen = t.elapsed().as_secs_f64();

        let mut rng = Rng::new(9);
        let picks: Vec<String> = (0..20_000)
            .map(|_| format!("customer/{}", rng.below(customers)))
            .collect();
        let (entity_rate, entity_p99) = time_each(picks.len(), |i| {
            assert!(db.row(&picks[i]).is_some());
        });
        let start = Instant::now();
        std::thread::scope(|s| {
            for t in 0..threads {
                let (db, picks) = (&db, &picks);
                s.spawn(move || {
                    for name in picks.iter().skip(t).step_by(threads) {
                        assert!(db.row(name).is_some());
                    }
                });
            }
        });
        let parallel_rate = picks.len() as f64 / start.elapsed().as_secs_f64();
        let (get_rate, _) = time_each(picks.len(), |i| {
            assert!(db.get(&picks[i], "plan").unwrap().is_some());
        });
        let runs = 20;
        let t = Instant::now();
        let mut agg = None;
        for _ in 0..runs {
            agg = Some(db.aggregate("balance").unwrap());
        }
        let sum_time = t.elapsed().as_secs_f64() / runs as f64;
        assert_eq!(agg.unwrap().count as usize, customers);
        let touched = placement.row_lanes(lanes, 0).len();
        storage.push(format!(
            "| {placement} | {touched} | {:.2}M | {} | {} | {:.1} B | {:.2}× | {} |",
            cells as f64 / 1e6,
            rate(cells as f64 / ingest),
            dur(sealing * 1e6),
            bytes as f64 / cells as f64,
            stats.imbalance(),
            dur(reopen * 1e6),
        ));
        reads.push(format!(
            "| {placement} | {} | {} | {} | {} | {} |",
            rate(entity_rate),
            dur(entity_p99),
            rate(parallel_rate),
            rate(get_rate),
            dur(sum_time * 1e6)
        ));
    }
    println!("### Writes and storage\n\n{}\n", storage.join("\n"));
    println!("### Reads\n\n{}\n", reads.join("\n"));
}
