//! P02 diagnostic scalar workload. Measures the embedded API, not network
//! server latency. Each run owns a new temporary directory; no existing data
//! is opened or removed. CSV on stdout, summaries on stderr.
use diagonal_store::{Durability, Options, Placement, Store, Tx, Value};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Barrier;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "diagonal-standard-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn next(seed: &mut u64, limit: usize) -> usize {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    ((*seed >> 32) as usize) % limit
}
fn ns(start: Instant) -> u128 { start.elapsed().as_nanos() }
fn set(db: &Store, key: &str, value: i64) {
    let mut tx = Tx::new();
    tx.set(key, "value", value);
    db.commit(tx).unwrap();
}
fn get(db: &Store, key: &str, expected: i64) {
    assert_eq!(db.get(key, "value").unwrap(), Some(Value::Int(expected)));
}

struct Report<W> { output: W, mode: &'static str, seed: u64 }
impl<W: Write> Report<W> {
    fn record(&mut self, name: &str, clients: usize, batch: usize,
              wall: u128, samples: &[Vec<u128>]) {
        let mut all = Vec::new();
        for (worker, values) in samples.iter().enumerate() {
            for (index, value) in values.iter().enumerate() {
                writeln!(self.output, "{},{},{},{},{},{},{},{}", self.mode,
                         self.seed, name, clients, batch, worker, index, value).unwrap();
            }
            all.extend(values.iter().copied());
        }
        all.sort_unstable();
        let pct = |p: usize| all[(all.len() * p).div_ceil(100) - 1];
        eprintln!("{},{},{},{},{},{},{:.2},{:.2},{},{},{},{}",
                  self.mode, self.seed, name, clients, batch, all.len(),
                  all.len() as f64 * 1e9 / wall.max(1) as f64,
                  all.len() as f64 * batch as f64 * 1e9 / wall.max(1) as f64,
                  pct(50), pct(95), pct(99), all.len() >= 1000);
    }
}

fn run<W: Write>(report: &mut Report<W>, n: usize, durability: Durability) {
    let dir = Temp::new();
    let options = Options { placement: Placement::Diagonal, lanes: 16,
                            durability, ..Options::default() };
    let db = Store::open(&dir.0, options).unwrap();
    let keys: Vec<String> = (0..n).map(|i| format!("scalar/{i}")).collect();
    let mut expected: Vec<i64> = (0..n as i64).collect();
    let mut lat = Vec::with_capacity(n);
    let start = Instant::now();
    for (i, key) in keys.iter().enumerate() {
        let t = Instant::now();
        set(&db, key, i as i64);
        lat.push(ns(t));
    }
    let wall = ns(start);
    report.record("single_insert", 1, 1, wall, &[lat]);
    for (key, &value) in keys.iter().zip(&expected) { get(&db, key, value); }

    // Same total payload per batch-size case; latency is per transaction.
    for batch in [100, 1000] {
        let total = n.max(10_000).div_ceil(batch) * batch;
        let batch_keys: Vec<_> = (0..total).map(|i| format!("batch/{batch}/{i}")).collect();
        let mut lat = Vec::new();
        let start = Instant::now();
        for (chunk, names) in batch_keys.chunks(batch).enumerate() {
            let t = Instant::now();
            let mut tx = Tx::new();
            for (i, name) in names.iter().enumerate() {
                tx.set(name, "value", (chunk * batch + i) as i64);
            }
            db.commit(tx).unwrap();
            lat.push(ns(t));
        }
        let wall = ns(start);
        report.record("bulk_insert", 1, batch, wall, &[lat]);
        for (i, key) in batch_keys.iter().enumerate() { get(&db, key, i as i64); }
    }

    let mut rng = report.seed;
    let picks: Vec<_> = (0..n).map(|_| next(&mut rng, n)).collect();
    for &i in picks.iter().take(1000) { get(&db, &keys[i], expected[i]); }
    let mut lat = Vec::with_capacity(n);
    let start = Instant::now();
    for &i in &picks {
        let t = Instant::now();
        get(&db, &keys[i], expected[i]);
        lat.push(ns(t));
    }
    let wall = ns(start);
    report.record("random_read", 1, 1, wall, &[lat]);

    let mut lat = Vec::with_capacity(n);
    let start = Instant::now();
    for (j, &i) in picks.iter().enumerate() {
        let value = -(j as i64) - 1;
        let t = Instant::now();
        set(&db, &keys[i], value);
        lat.push(ns(t));
        expected[i] = value;
    }
    let wall = ns(start);
    report.record("random_update", 1, 1, wall, &[lat]);
    for (key, &value) in keys.iter().zip(&expected) { get(&db, key, value); }

    // Each worker owns a disjoint key set. This checks exact values while
    // stressing shared engine locks without ambiguous last-writer ordering.
    for clients in [1, 2, 4, 8, 16] {
        for write_pct in [0, 5, 50, 100] {
            let per_worker = n.div_ceil(clients);
            let worker_keys: Vec<Vec<String>> = (0..clients).map(|w|
                (0..128).map(|i| format!("mixed/{clients}/{write_pct}/{w}/{i}")).collect()
            ).collect();
            for names in &worker_keys {
                let mut tx = Tx::new();
                for name in names { tx.set(name, "value", 0_i64); }
                db.commit(tx).unwrap();
            }
            let barrier = Barrier::new(clients + 1);
            let seed = report.seed;
            let (wall, samples) = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (w, names) in worker_keys.iter().enumerate() {
                    let db = &db;
                    let barrier = &barrier;
                    handles.push(scope.spawn(move || {
                        let mut rng = seed.wrapping_add(w as u64 + 1);
                        let schedule: Vec<_> = (0..per_worker).map(|_|
                            (next(&mut rng, names.len()), next(&mut rng, 100) < write_pct)
                        ).collect();
                        let mut expected = vec![0_i64; names.len()];
                        let mut lat = Vec::with_capacity(per_worker);
                        barrier.wait();
                        for (j, (i, write)) in schedule.into_iter().enumerate() {
                            let t = Instant::now();
                            if write {
                                let v = j as i64 + 1;
                                set(db, &names[i], v);
                                expected[i] = v;
                            } else {
                                get(db, &names[i], expected[i]);
                            }
                            lat.push(ns(t));
                        }
                        (lat, expected)
                    }));
                }
                let start = Instant::now();
                barrier.wait();
                let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
                let wall = ns(start);
                (wall, results)
            });
            for (names, (_, expected)) in worker_keys.iter().zip(&samples) {
                for (key, &value) in names.iter().zip(expected) { get(&db, key, value); }
            }
            let samples: Vec<_> = samples.into_iter().map(|(lat, _)| lat).collect();
            report.record(&format!("mixed_write{write_pct}"), clients, 1, wall, &samples);
        }
    }
    db.seal().unwrap();
    drop(db);
    let db = Store::open(&dir.0, options).unwrap();
    for (key, &value) in keys.iter().zip(&expected) { get(&db, key, value); }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(args.len(), 3, "usage: standard sync|write seed samples");
    let (mode, durability) = match args[0].as_str() {
        "sync" => ("sync", Durability::Sync),
        "write" => ("write", Durability::Write),
        _ => panic!("expected sync or write"),
    };
    let seed: u64 = args[1].parse().unwrap();
    let n: usize = args[2].parse().unwrap();
    assert!((1000..=1_000_000).contains(&n));
    let mut report = Report { output: io::BufWriter::new(io::stdout().lock()), mode, seed };
    writeln!(report.output, "durability,seed,workload,clients,batch,worker,index,latency_ns").unwrap();
    eprintln!("durability,seed,workload,clients,batch,samples,transactions_per_second,items_per_second,p50_ns,p95_ns,p99_ns,p99_sample_count_eligible");
    run(&mut report, n, durability);
    report.output.flush().unwrap();
}
