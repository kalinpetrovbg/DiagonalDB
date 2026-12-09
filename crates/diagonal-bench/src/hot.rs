//! Phase 1d: hot entities. Many writers on a few popular entities, on
//! DiagonalDB under three placements and (with `--features postgres`) on
//! PostgreSQL with the field in a JSONB document or in a row of its own.
//!
//! ```text
//! cargo run --release -p diagonal-bench -- hot                                   # DiagonalDB only
//! cargo run --release -p diagonal-bench --features postgres -- postgres-hot     # and PostgreSQL
//! ```
//!
//! Every writer runs for a fixed time and commits one field write per
//! transaction: `profile.live.<field>` of a customer. The customers are the
//! Phase 1c data set; the hot ones are `customer/0` .. `customer/15`.

use std::path::PathBuf;
use std::sync::Barrier;
use std::time::{Duration, Instant};

use diagonal_store::{Durability, Options, Placement, Store, Tx};

use crate::engine::{self, Customer};
use crate::rate;
use crate::workload::Rng;

/// Which fields a writer picks from.
#[derive(Clone, Copy)]
pub(crate) enum Fields {
    /// Any of `f0` .. `f{n-1}`, at random.
    Random(usize),
    /// Writer `t` always writes `w{t}`.
    OwnPerWriter,
    /// Every writer writes `all`.
    Same,
}

impl Fields {
    pub(crate) fn names(self, writer: usize) -> Vec<String> {
        match self {
            Fields::Random(n) => (0..n).map(|i| format!("f{i}")).collect(),
            Fields::OwnPerWriter => vec![format!("w{writer}")],
            Fields::Same => vec!["all".to_string()],
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Workload {
    pub name: &'static str,
    /// Writers pick among `customer/0` .. `customer/{entities-1}`.
    pub entities: usize,
    pub fields: Fields,
}

pub(crate) struct Plan {
    pub workloads: Vec<Workload>,
    pub threads: Vec<usize>,
    pub secs: f64,
    /// Writers and readers of the mixed run (one hot entity, own fields).
    pub mixed: (usize, usize),
}

impl Plan {
    fn new(customers: usize, quick: bool) -> Plan {
        Plan {
            workloads: vec![
                Workload {
                    name: "uniform: any customer, any of 16 fields",
                    entities: customers,
                    fields: Fields::Random(16),
                },
                Workload {
                    name: "16 hot customers, any of 16 fields",
                    entities: 16,
                    fields: Fields::Random(16),
                },
                Workload {
                    name: "1 hot customer, each writer its own field",
                    entities: 1,
                    fields: Fields::OwnPerWriter,
                },
                Workload {
                    name: "1 hot customer, all writers one field",
                    entities: 1,
                    fields: Fields::Same,
                },
            ],
            threads: vec![1, 2, 4],
            secs: if quick { 0.5 } else { 2.0 },
            mixed: (2, 2),
        }
    }

    /// Row labels, in the order every system reports its numbers.
    fn labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        for w in &self.workloads {
            for t in &self.threads {
                out.push(format!(
                    "{}, {t} writer{}",
                    w.name,
                    if *t == 1 { "" } else { "s" }
                ));
            }
        }
        let (w, r) = self.mixed;
        out.push(format!("1 hot customer, {w} writers + {r} readers: writes"));
        out.push(format!(
            "1 hot customer, {w} writers + {r} readers: whole-entity reads"
        ));
        out
    }
}

/// Runs `body(thread)` on `threads` threads that start together; returns
/// what they return.
pub(crate) fn together<T: Send>(threads: usize, body: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let start = Barrier::new(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (body, start) = (&body, &start);
                s.spawn(move || {
                    start.wait();
                    body(t)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("worker panicked"))
            .collect()
    })
}

/// Commits one field write per transaction until the time is up.
fn write_for(db: &Store, entities: usize, paths: &[String], secs: f64, seed: u64) -> u64 {
    let mut rng = Rng::new(seed);
    let stop = Instant::now() + Duration::from_secs_f64(secs);
    let mut n = 0u64;
    while Instant::now() < stop {
        let entity = format!("customer/{}", rng.below(entities));
        let path = &paths[rng.below(paths.len())];
        let mut tx = Tx::new();
        tx.set(&entity, path, n as i64);
        db.commit(tx).expect("commit");
        n += 1;
    }
    n
}

fn paths(fields: Fields, writer: usize) -> Vec<String> {
    fields
        .names(writer)
        .into_iter()
        .map(|f| format!("profile.live.{f}"))
        .collect()
}

fn diagonal(data: &[Customer], placement: Placement, plan: &Plan) -> Vec<f64> {
    let dir: PathBuf = std::env::temp_dir().join("diagonaldb-hot");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        lanes: 16,
        placement,
        seal_threshold: 1 << 20,
        log_limit: 64 << 20,
        max_tiles: 8,
        durability: Durability::Buffer,
    };
    let db = Store::open(&dir, opts).expect("open");
    engine::load(&db, data);
    db.seal().expect("seal");
    db.compact().expect("compact");
    let mut out = Vec::new();
    for w in &plan.workloads {
        for &t in &plan.threads {
            let done = together(t, |k| {
                write_for(
                    &db,
                    w.entities,
                    &paths(w.fields, k),
                    plan.secs,
                    100 + k as u64,
                )
            });
            out.push(done.iter().sum::<u64>() as f64 / plan.secs);
        }
    }
    let (writers, readers) = plan.mixed;
    let done = together(writers + readers, |k| {
        if k < writers {
            write_for(
                &db,
                1,
                &paths(Fields::OwnPerWriter, k),
                plan.secs,
                200 + k as u64,
            )
        } else {
            let stop = Instant::now() + Duration::from_secs_f64(plan.secs);
            let mut n = 0u64;
            while Instant::now() < stop {
                let view = db.row("customer/0").expect("hot customer");
                assert!(!view.to_json().to_string().is_empty());
                n += 1;
            }
            n
        }
    });
    out.push(done[..writers].iter().sum::<u64>() as f64 / plan.secs);
    out.push(done[writers..].iter().sum::<u64>() as f64 / plan.secs);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// A system's name and its numbers, in the order of [`Plan::labels`].
pub(crate) type Column = (String, Vec<f64>);

/// Adds the PostgreSQL columns; returns the server version.
#[cfg(feature = "postgres")]
fn postgres(conn: &str, data: &[Customer], plan: &Plan, columns: &mut Vec<Column>) -> String {
    match crate::pghot::measure(conn, data, plan) {
        Ok((version, cols)) => {
            columns.extend(cols);
            version
        }
        Err(e) => {
            let detail = e
                .as_db_error()
                .map_or(String::new(), |d| format!(": {}", d.message()));
            eprintln!("postgres: {e}{detail}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(feature = "postgres"))]
fn postgres(conn: &str, _: &[Customer], _: &Plan, _: &mut Vec<Column>) -> String {
    eprintln!("the postgres-hot mode needs --features postgres (server: {conn})");
    String::new()
}

pub fn run(scale: usize, pg: Option<&str>) {
    let customers = 100_000 / scale;
    let plan = Plan::new(customers, scale > 1);
    let data = engine::generate(customers, 5_000);
    let mut columns: Vec<Column> = Vec::new();
    for placement in [Placement::ByRow, Placement::Shapes(1), Placement::Diagonal] {
        columns.push((
            format!("DiagonalDB, {placement}"),
            diagonal(&data, placement, &plan),
        ));
    }
    let version = match pg {
        Some(conn) => postgres(conn, &data, &plan, &mut columns),
        None => String::new(),
    };
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("## Hot entities: committed writes per second\n");
    println!(
        "{customers} customers (the Phase 1c data). One transaction per write of \
         `profile.live.<field>`; each run lasts {:.1} s. DiagonalDB: 16 lanes, embedded, \
         log buffered (`Durability::Buffer`). {}{cpus} CPUs.\n",
        plan.secs,
        if version.is_empty() {
            String::new()
        } else {
            format!(
                "PostgreSQL {version}: the same writes in a server-side procedure that \
                 commits after each one, `synchronous_commit` and `fsync` off. "
            )
        }
    );
    let names: Vec<&str> = columns.iter().map(|(n, _)| n.as_str()).collect();
    println!("| workload | {} |", names.join(" | "));
    println!("|---|{}", "---|".repeat(names.len()));
    for (i, label) in plan.labels().iter().enumerate() {
        let cells: Vec<String> = columns.iter().map(|(_, v)| rate(v[i])).collect();
        println!("| {label} | {} |", cells.join(" | "));
    }
    println!();
}
