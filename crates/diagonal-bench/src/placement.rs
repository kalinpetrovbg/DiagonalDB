//! Phase 1f: does the diagonal placement earn its place?
//!
//! Lanes are independent servers of fixed capacity, each with a FIFO queue.
//! Operations arrive open-loop as a Poisson process. Each is split into one
//! request per lane holding its cells, and completes with its last request.
//! For every placement, a bisection finds the highest arrival rate at which
//! the p99 of whole-entity reads stays within a latency target.
//!
//! The cells are the Phase 1c data set as the engine stores it, with the ids
//! the engine's catalog gave them, placed by the engine's own placement
//! function. Request costs are measured in the engine.
//!
//! The design and the kill criterion were fixed before any run:
//! `docs/phase1f-placement.md`.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use diagonal_store::{ColumnId, Durability, Key, Options, Placement, RowId, Shape, Store, Tx};

use crate::engine::{self, DAYS, FIRST_DAY};
use crate::graph::{hash_lane, Graph, GraphLayout, Placed as GraphPlaced};
use crate::workload::{Rng, Zipf};
use crate::{dur, rate};

const CUSTOMERS: usize = 100_000;
const PRODUCTS: usize = 5_000;
/// Fields `profile.live.f0 ..`: every write goes to one of them.
const LIVE: usize = 16;
const SEEDS: u64 = 5;
const OPS: usize = 400_000;
const WARMUP: usize = 50_000;
/// Bisection steps: the rate is found to within 1/2^16 of the ideal.
const STEPS: usize = 16;
/// The diagonal must beat placement by row by this factor.
const KILL: f64 = 1.5;

// ---------------------------------------------------------------- placements

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    Engine(Placement),
    /// `column mod lanes`: a column lives on one lane.
    ByColumn,
    /// Lanes as a `side × side` grid: `(row mod side) · side + column mod side`.
    /// A row and a column each span `side` lanes.
    Grid2D,
    /// Every cell on a lane chosen by a hash of `(row, column)`.
    Hashed,
}

impl Layout {
    const ALL: [Layout; 7] = [
        Layout::Engine(Placement::ByRow),
        Layout::ByColumn,
        Layout::Engine(Placement::Shapes(1)),
        Layout::Engine(Placement::Banded(4)),
        Layout::Grid2D,
        Layout::Hashed,
        Layout::Engine(Placement::Diagonal),
    ];

    fn lane(self, lanes: usize, row: RowId, col: ColumnId, shape: Shape) -> usize {
        match self {
            Layout::Engine(p) => p.lane(lanes, row, col, shape),
            Layout::ByColumn => col as usize % lanes,
            Layout::Grid2D => {
                let side = grid_side(lanes);
                (row as usize % side) * side + col as usize % side
            }
            Layout::Hashed => hash_lane(lanes, row as usize, col as usize),
        }
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Layout::Engine(p) => fmt::Display::fmt(p, f),
            Layout::ByColumn => f.write_str("by column"),
            Layout::Grid2D => f.write_str("2D grid"),
            Layout::Hashed => f.write_str("hashed by cell"),
        }
    }
}

fn grid_side(lanes: usize) -> usize {
    let side = (lanes as f64).sqrt().round() as usize;
    assert_eq!(side * side, lanes, "a 2D grid needs a square lane count");
    side
}

const GRAPH_LAYOUTS: [GraphLayout; 6] = [
    GraphLayout::BySource,
    GraphLayout::ByDestination,
    GraphLayout::Grid2D,
    GraphLayout::Banded(4),
    GraphLayout::Hashed,
    GraphLayout::Diagonal,
];

// --------------------------------------------------------------- data model

/// Per item, the lanes holding its cells and how many: `(lane, cells)`.
#[derive(Default)]
struct Spans {
    off: Vec<u32>,
    ent: Vec<(u16, u32)>,
}

impl Spans {
    /// Appends one item from per-lane counts, and zeroes them.
    fn push(&mut self, counts: &mut [u32]) {
        if self.off.is_empty() {
            self.off.push(0);
        }
        for (lane, n) in counts.iter_mut().enumerate() {
            if *n > 0 {
                self.ent.push((lane as u16, *n));
                *n = 0;
            }
        }
        self.off.push(self.ent.len() as u32);
    }

    fn get(&self, i: u32) -> &[(u16, u32)] {
        let i = i as usize;
        &self.ent[self.off[i] as usize..self.off[i + 1] as usize]
    }
}

/// The cells of the data set, by the engine's ids.
pub struct Cells {
    pub cells: Vec<(RowId, ColumnId, Shape)>,
    pub rows: usize,
    /// Row id of `customer/i`.
    pub customers: Vec<RowId>,
    /// Column ids of the live fields.
    pub live: Vec<ColumnId>,
    /// Columns a scan may read: the aggregates, then the `bought` column of
    /// every product by popularity rank (`None`: nobody bought it).
    pub scans: Vec<Option<ColumnId>>,
    pub aggregates: usize,
}

/// One placement of the cells over `lanes` lanes.
struct Model {
    lanes: usize,
    /// Whole-entity reads (customers), or out-neighbours (graph).
    rows: Spans,
    /// In-neighbours (graph only).
    ins: Spans,
    /// Lane of each write target: `customer · LIVE + field`.
    writes: Vec<u16>,
    scans: Spans,
}

impl Model {
    fn place(data: &Cells, layout: Layout, lanes: usize) -> Model {
        let mut customer_of = vec![u32::MAX; data.rows];
        for (i, &r) in data.customers.iter().enumerate() {
            customer_of[r as usize] = i as u32;
        }
        let scan_of: HashMap<ColumnId, usize> = data
            .scans
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.map(|c| (c, i)))
            .collect();
        let mut row_counts = vec![0u32; data.customers.len() * lanes];
        let mut scan_counts = vec![0u32; data.scans.len() * lanes];
        for &(r, c, shape) in &data.cells {
            let lane = layout.lane(lanes, r, c, shape);
            let i = customer_of[r as usize];
            if i != u32::MAX {
                row_counts[i as usize * lanes + lane] += 1;
            }
            if let Some(&s) = scan_of.get(&c) {
                scan_counts[s * lanes + lane] += 1;
            }
        }
        let mut rows = Spans::default();
        for chunk in row_counts.chunks_mut(lanes) {
            rows.push(chunk);
        }
        let mut scans = Spans::default();
        for chunk in scan_counts.chunks_mut(lanes) {
            scans.push(chunk);
        }
        let live_shape = Key::Field("profile.live.f0".into()).shape();
        let writes = data
            .customers
            .iter()
            .flat_map(|&r| {
                data.live
                    .iter()
                    .map(move |&c| layout.lane(lanes, r, c, live_shape) as u16)
            })
            .collect();
        Model {
            lanes,
            rows,
            ins: Spans::default(),
            writes,
            scans,
        }
    }

    fn graph(g: &Graph, layout: GraphLayout, lanes: usize) -> Model {
        let placed = GraphPlaced::new(g, layout, lanes);
        let mut counts = vec![0u32; lanes];
        let mut rows = Spans::default();
        let mut ins = Spans::default();
        for v in 0..g.vertices {
            for w in placed.out_work(v) {
                counts[w.lane] = w.cells as u32;
            }
            rows.push(&mut counts);
            for w in placed.in_work(v) {
                counts[w.lane] = w.cells as u32;
            }
            ins.push(&mut counts);
        }
        Model {
            lanes,
            rows,
            ins,
            writes: Vec::new(),
            scans: Spans::default(),
        }
    }
}

// ---------------------------------------------------------------- workloads

#[derive(Clone, Copy, Debug)]
enum Op {
    /// A whole-entity read (or out-neighbours in the graph).
    Read(u32),
    /// In-neighbours (graph).
    ReadIn(u32),
    /// A single-field write: index into `Model::writes`.
    Write(u32),
    Scan(u32),
}

/// Operations with their inter-arrival gaps at rate 1 (unit-mean exponentials).
struct Stream {
    ops: Vec<Op>,
    gaps: Vec<f64>,
}

fn gap(rng: &mut Rng) -> f64 {
    -(1.0 - rng.unit()).ln()
}

/// The agent-memory mix: half whole-entity reads, half single-field writes,
/// customers by Zipf rank over a seeded permutation, and a fraction of
/// scans (half aggregates over a uniform column, half buyers of a product
/// drawn by Zipf 1.0).
fn memory_stream(
    seed: u64,
    zipf: &Zipf,
    customers: usize,
    aggregates: usize,
    scan_fraction: f64,
) -> Stream {
    let mut rng = Rng::new(0xD1A6 ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut by_rank: Vec<u32> = (0..customers as u32).collect();
    for i in (1..customers).rev() {
        by_rank.swap(i, rng.below(i + 1));
    }
    let products = Zipf::new(PRODUCTS, 1.0);
    let mut ops = Vec::with_capacity(OPS + WARMUP);
    let mut gaps = Vec::with_capacity(OPS + WARMUP);
    for _ in 0..OPS + WARMUP {
        gaps.push(gap(&mut rng));
        let op = if rng.unit() < scan_fraction {
            if rng.below(2) == 0 {
                Op::Scan(rng.below(aggregates) as u32)
            } else {
                Op::Scan((aggregates + products.sample(&mut rng)) as u32)
            }
        } else {
            let c = by_rank[zipf.sample(&mut rng)];
            if rng.below(2) == 0 {
                Op::Read(c)
            } else {
                Op::Write(c * LIVE as u32 + rng.below(LIVE) as u32)
            }
        };
        ops.push(op);
    }
    Stream { ops, gaps }
}

/// Half out-neighbour, half in-neighbour reads of vertices by popularity.
fn graph_stream(seed: u64, g: &Graph, zipf: &Zipf) -> Stream {
    let mut rng = Rng::new(0x6A9F ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut ops = Vec::with_capacity(OPS + WARMUP);
    let mut gaps = Vec::with_capacity(OPS + WARMUP);
    for _ in 0..OPS + WARMUP {
        gaps.push(gap(&mut rng));
        let rank = zipf.sample(&mut rng);
        ops.push(if rng.below(2) == 0 {
            Op::Read(g.source_of_rank(rank) as u32)
        } else {
            Op::ReadIn(g.destination_of_rank(rank) as u32)
        });
    }
    Stream { ops, gaps }
}

// ---------------------------------------------------------------- simulation

/// Request costs on a lane, in µs.
#[derive(Clone, Copy, Debug)]
pub struct Costs {
    /// Overhead of one request on a lane.
    pub o: f64,
    /// Per cell of a read.
    pub b: f64,
    /// Per cell of a column scan.
    pub b_scan: f64,
    /// One single-field write.
    pub w: f64,
    /// Network latency added to every operation.
    pub latency: f64,
    /// The p99 target for whole-entity reads.
    pub slo: f64,
}

fn p99(xs: &mut [f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let k = ((xs.len() - 1) as f64 * 0.99).round() as usize;
    *xs.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1
}

/// The p99 of reads when operations arrive at `lambda` per µs.
fn read_p99(m: &Model, k: &Costs, s: &Stream, lambda: f64) -> f64 {
    let mut free = vec![0f64; m.lanes];
    let mut lat = Vec::with_capacity(s.ops.len());
    // A backlog this long never drains within the run: the rate is over.
    let limit = 1000.0 * k.slo;
    let mut t = 0.0;
    for (i, (&op, &g)) in s.ops.iter().zip(&s.gaps).enumerate() {
        t += g / lambda;
        let (reqs, per_cell, read) = match op {
            Op::Read(r) => (m.rows.get(r), k.b, true),
            Op::ReadIn(v) => (m.ins.get(v), k.b, true),
            Op::Scan(x) => (m.scans.get(x), k.b_scan, false),
            Op::Write(x) => {
                let lane = m.writes[x as usize] as usize;
                let end = free[lane].max(t) + k.o + k.w;
                free[lane] = end;
                if end - t > limit {
                    return f64::INFINITY;
                }
                continue;
            }
        };
        let mut done = t;
        for &(lane, n) in reqs {
            let lane = lane as usize;
            let end = free[lane].max(t) + k.o + per_cell * n as f64;
            free[lane] = end;
            done = done.max(end);
        }
        if done - t > limit {
            return f64::INFINITY;
        }
        if read && i >= WARMUP {
            lat.push(done - t + k.latency);
        }
    }
    p99(&mut lat)
}

/// The read p99 at a rate so low that requests never queue.
fn idle_p99(m: &Model, k: &Costs, s: &Stream) -> f64 {
    let ideal = m.lanes as f64 / mean_work(m, k, s);
    read_p99(m, k, s, ideal * 1e-6)
}

/// Mean lane work of one operation, in µs.
fn mean_work(m: &Model, k: &Costs, s: &Stream) -> f64 {
    let total: f64 = s
        .ops
        .iter()
        .map(|&op| {
            let (reqs, per_cell) = match op {
                Op::Read(r) => (m.rows.get(r), k.b),
                Op::ReadIn(v) => (m.ins.get(v), k.b),
                Op::Scan(x) => (m.scans.get(x), k.b_scan),
                Op::Write(_) => return k.o + k.w,
            };
            reqs.iter()
                .map(|&(_, n)| k.o + per_cell * n as f64)
                .sum::<f64>()
        })
        .sum();
    total / s.ops.len() as f64
}

/// The highest rate (operations per second) whose read p99 meets the target.
/// Bounded by the ideal rate, at which the lanes would be busy all the time.
fn max_rate(m: &Model, k: &Costs, s: &Stream) -> f64 {
    let ideal = m.lanes as f64 / mean_work(m, k, s);
    let ok = |lambda: f64| read_p99(m, k, s, lambda) <= k.slo;
    let (mut lo, mut hi) = (ideal * 1e-4, ideal);
    if !ok(lo) {
        return 0.0;
    }
    if ok(hi) {
        return hi * 1e6;
    }
    for _ in 0..STEPS {
        let mid = (lo + hi) / 2.0;
        if ok(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo * 1e6
}

/// Runs `jobs` on every hardware thread.
fn parallel<T: Send>(jobs: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..jobs).map(|_| None).collect());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(jobs) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs {
                    break;
                }
                let r = f(i);
                out.lock().unwrap()[i] = Some(r);
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every job ran"))
        .collect()
}

/// Rates of every model on every stream: `[model][seed]`.
fn rates(models: &[Model], k: &Costs, streams: &[Stream]) -> Vec<Vec<f64>> {
    let n = streams.len();
    let flat = parallel(models.len() * n, |i| {
        max_rate(&models[i / n], k, &streams[i % n])
    });
    flat.chunks(n).map(|c| c.to_vec()).collect()
}

fn median(xs: &[f64]) -> f64 {
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

// --------------------------------------------------------------- calibration

/// Request costs measured in the engine.
pub struct Calibration {
    /// Mean time of one whole-entity read (as JSON), by lanes touched.
    pub reads: Vec<(Placement, usize, f64)>,
    pub cells_per_row: f64,
    pub o: f64,
    pub b: f64,
    pub w: f64,
    pub b_scan: f64,
}

fn open(placement: Placement, data: &[engine::Customer]) -> (Store, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "diagonaldb-1f-{}",
        placement.to_string().replace([' ', '='], "-")
    ));
    let _ = fs::remove_dir_all(&dir);
    let opts = Options {
        lanes: 16,
        placement,
        seal_threshold: 1 << 20,
        log_limit: 64 << 20,
        max_tiles: 8,
        durability: Durability::Write,
    };
    let db = Store::open(&dir, opts).expect("open");
    engine::load(&db, data);
    for chunk in data.chunks(1000) {
        let mut tx = Tx::new();
        for c in chunk {
            for f in 0..LIVE {
                tx.set(&c.id, &format!("profile.live.f{f}"), f as i64);
            }
        }
        db.commit(tx).expect("commit");
    }
    db.seal().expect("seal");
    db.compact().expect("compact");
    (db, dir)
}

/// Mean µs of `f` over `n` calls; the median of five rounds.
fn mean_us(n: usize, mut f: impl FnMut(usize)) -> f64 {
    let mut rounds: Vec<f64> = (0..5)
        .map(|round| {
            let t = Instant::now();
            for i in 0..n {
                f(round * n + i);
            }
            t.elapsed().as_secs_f64() * 1e6 / n as f64
        })
        .collect();
    rounds.sort_by(|a, b| a.total_cmp(b));
    rounds[2]
}

fn calibrate() -> (Cells, Calibration) {
    let data = engine::generate(CUSTOMERS, PRODUCTS);
    let mut rng = Rng::new(9);
    let picks: Vec<String> = (0..5 * 20_000)
        .map(|_| format!("customer/{}", rng.below(CUSTOMERS)))
        .collect();
    let mut cells = None;
    let mut reads = Vec::new();
    let mut w = 0.0;
    let mut b_scan = 0.0;
    for placement in [Placement::ByRow, Placement::Banded(4), Placement::Diagonal] {
        let (db, dir) = open(placement, &data);
        for p in picks.iter().take(20_000) {
            assert!(db.row_json(p).is_some());
        }
        let t = mean_us(20_000, |i| assert!(db.row_json(&picks[i]).is_some()));
        let touched = placement.row_lanes(16, 0).len();
        reads.push((placement, touched, t));
        if placement == Placement::ByRow {
            let id = |name: &str| db.row_id(name);
            let customers: Vec<RowId> = (0..CUSTOMERS)
                .map(|i| id(&format!("customer/{i}")).expect("customer"))
                .collect();
            let live = (0..LIVE)
                .map(|f| {
                    db.column_id(&Key::Field(format!("profile.live.f{f}")))
                        .expect("live field")
                })
                .collect();
            let mut aggregate_keys = vec![
                Key::Field("balance".into()),
                Key::Field("plan".into()),
                Key::Field("active".into()),
            ];
            aggregate_keys.extend((0..DAYS).map(|d| Key::Series {
                name: "usage".into(),
                bucket: FIRST_DAY + d,
            }));
            aggregate_keys.push(Key::Vector("embedding".into()));
            let aggregates = aggregate_keys.len();
            let mut scans: Vec<Option<ColumnId>> = aggregate_keys
                .iter()
                .map(|k| Some(db.column_id(k).expect("aggregate column")))
                .collect();
            scans.extend((0..PRODUCTS).map(|p| {
                id(&format!("product/{p}")).and_then(|target| {
                    db.column_id(&Key::Edge {
                        label: "bought".into(),
                        target,
                    })
                })
            }));
            let all = db.cell_ids();
            let rows = all
                .iter()
                .map(|c| c.0)
                .chain(customers.iter().copied())
                .max()
                .map_or(0, |r| r as usize + 1);
            cells = Some(Cells {
                cells: all,
                rows,
                customers,
                live,
                scans,
                aggregates,
            });
            let runs = 20;
            let t = Instant::now();
            for _ in 0..runs {
                assert_eq!(db.aggregate("balance").unwrap().count as usize, CUSTOMERS);
            }
            let wall = t.elapsed().as_secs_f64() * 1e6 / runs as f64;
            let parallel = std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(16);
            b_scan = wall * parallel as f64 / CUSTOMERS as f64;
        }
        if placement == Placement::Diagonal {
            let mut rng = Rng::new(17);
            let targets: Vec<(String, String, i64)> = (0..5 * 10_000)
                .map(|i| {
                    (
                        format!("customer/{}", rng.below(CUSTOMERS)),
                        format!("profile.live.f{}", rng.below(LIVE)),
                        i as i64,
                    )
                })
                .collect();
            w = mean_us(10_000, |i| {
                let (e, f, v) = &targets[i];
                let mut tx = Tx::new();
                tx.set(e, f, *v);
                db.commit(tx).expect("commit");
            });
        }
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
    let cells = cells.expect("cells taken from the by-row store");
    let n = cells.customers.len() as f64;
    let customer_cells = {
        let mut is_customer = vec![false; cells.rows];
        for &r in &cells.customers {
            is_customer[r as usize] = true;
        }
        cells
            .cells
            .iter()
            .filter(|c| is_customer[c.0 as usize])
            .count() as f64
    };
    let cells_per_row = customer_cells / n;
    // Least squares of read time on lanes touched: t = o·lanes + b·cells.
    let m = reads.len() as f64;
    let mx = reads.iter().map(|r| r.1 as f64).sum::<f64>() / m;
    let my = reads.iter().map(|r| r.2).sum::<f64>() / m;
    let sxy: f64 = reads.iter().map(|r| (r.1 as f64 - mx) * (r.2 - my)).sum();
    let sxx: f64 = reads.iter().map(|r| (r.1 as f64 - mx).powi(2)).sum();
    let o = (sxy / sxx).max(0.01);
    let b = ((my - o * mx) / cells_per_row).max(0.001);
    (
        cells,
        Calibration {
            reads,
            cells_per_row,
            o,
            b,
            w,
            b_scan,
        },
    )
}

// ------------------------------------------------------------------- report

struct Regime {
    name: &'static str,
    costs: Costs,
}

fn regimes(cal: &Calibration) -> [Regime; 2] {
    [
        Regime {
            name: "A, shard per core",
            costs: Costs {
                o: cal.o,
                b: cal.b,
                b_scan: cal.b_scan,
                w: cal.w,
                latency: 0.0,
                slo: 100.0,
            },
        },
        Regime {
            name: "B, cluster",
            costs: Costs {
                o: 10.0,
                b: cal.b,
                b_scan: cal.b_scan,
                w: cal.w,
                latency: 50.0,
                slo: 1000.0,
            },
        },
    ]
}

/// Median rate of each layout and its ratio to the first (by row / by source).
fn summary(r: &[Vec<f64>]) -> Vec<(f64, f64, f64, f64)> {
    let base = median(&r[0]);
    r.iter()
        .map(|seeds| {
            let med = median(seeds);
            let lo = seeds.iter().cloned().fold(f64::INFINITY, f64::min);
            let hi = seeds.iter().cloned().fold(0.0, f64::max);
            (med, if base > 0.0 { med / base } else { f64::NAN }, lo, hi)
        })
        .collect()
}

fn detail_table(names: &[String], r: &[Vec<f64>], base: &str) {
    println!("| placement | highest rate within the target | × {base} | range over seeds |");
    println!("|---|---|---|---|");
    for (name, (med, ratio, lo, hi)) in names.iter().zip(summary(r)) {
        println!(
            "| {name} | {} | {ratio:.2}× | {} – {} |",
            rate(med),
            rate(lo),
            rate(hi)
        );
    }
    println!();
}

fn compact_row(label: &str, r: &[Vec<f64>]) -> String {
    let cells: Vec<String> = summary(r)
        .into_iter()
        .map(|(med, ratio, _, _)| format!("{} ({ratio:.2}×)", rate(med)))
        .collect();
    format!("| {label} | {} |", cells.join(" | "))
}

fn header(first: &str, names: &[String]) {
    println!("| {first} | {} |", names.join(" | "));
    println!("|---|{}", "---|".repeat(names.len()));
}

pub fn run() {
    println!("# Phase 1f: placement under independent lanes\n");
    let started = Instant::now();
    let (data, cal) = calibrate();
    println!("## Calibration\n");
    println!(
        "{} cells, {:.1} per customer. Whole-entity reads as JSON, one thread, 16 lanes:\n",
        data.cells.len(),
        cal.cells_per_row
    );
    println!("| placement | lanes a read touches | mean read |");
    println!("|---|---|---|");
    for (p, touched, t) in &cal.reads {
        println!("| {p} | {touched} | {} |", dur(*t));
    }
    println!(
        "\nFit: o = {:.3} µs per lane request, b = {:.3} µs per cell. One write: w = {:.2} µs. \
         Scan: b_scan = {:.4} µs per cell.\n",
        cal.o, cal.b, cal.w, cal.b_scan
    );
    let names: Vec<String> = Layout::ALL.iter().map(|l| l.to_string()).collect();
    let regimes = regimes(&cal);
    let zipf_cache = |s: f64| Zipf::new(CUSTOMERS, s);
    let streams_for = |zipf: &Zipf, scans: f64| -> Vec<Stream> {
        (0..SEEDS)
            .map(|seed| memory_stream(seed, zipf, CUSTOMERS, data.aggregates, scans))
            .collect()
    };
    let models_16: Vec<Model> = Layout::ALL
        .iter()
        .map(|&l| Model::place(&data, l, 16))
        .collect();
    let zipf1 = zipf_cache(1.0);
    let primary = streams_for(&zipf1, 0.0);

    let mut verdict = Vec::new();
    println!("## Primary workload: agent memory, 16 lanes, Zipf 1.0\n");
    for regime in &regimes {
        println!(
            "### Regime {} (o = {:.2} µs, L = {} µs, read p99 target {})\n",
            regime.name,
            regime.costs.o,
            regime.costs.latency,
            dur(regime.costs.slo)
        );
        let r = rates(&models_16, &regime.costs, &primary);
        detail_table(&names, &r, "by row");
        let ratios: Vec<f64> = summary(&r).iter().map(|x| x.1).collect();
        verdict.push((regime.name, ratios));
    }

    println!("## Analytics added: 0.1% column scans\n");
    let analytics = streams_for(&zipf1, 0.001);
    for regime in &regimes {
        println!("### Regime {}\n", regime.name);
        detail_table(
            &names,
            &rates(&models_16, &regime.costs, &analytics),
            "by row",
        );
    }
    drop(analytics);

    println!("## Skew\n");
    for regime in &regimes {
        println!("### Regime {}\n", regime.name);
        header("Zipf s", &names);
        for s in [0.0, 0.8, 1.0, 1.2] {
            let r = if s == 1.0 {
                rates(&models_16, &regime.costs, &primary)
            } else {
                let zipf = zipf_cache(s);
                rates(&models_16, &regime.costs, &streams_for(&zipf, 0.0))
            };
            println!("{}", compact_row(&format!("{s}"), &r));
        }
        println!();
    }

    println!("## 64 lanes\n");
    let models_64: Vec<Model> = Layout::ALL
        .iter()
        .map(|&l| Model::place(&data, l, 64))
        .collect();
    for regime in &regimes {
        println!("### Regime {}\n", regime.name);
        detail_table(
            &names,
            &rates(&models_64, &regime.costs, &primary),
            "by row",
        );
    }
    drop(models_64);

    println!("## Per-request overhead, regime A\n");
    header("o", &names);
    for o in [0.1, 0.3, 1.0, 3.0, 10.0, 30.0] {
        let costs = Costs {
            o,
            ..regimes[0].costs
        };
        println!(
            "{}",
            compact_row(&format!("{o} µs"), &rates(&models_16, &costs, &primary))
        );
    }
    println!();
    drop(primary);
    drop(models_16);

    println!("## Graph: 65,536 vertices, 1M edges, Zipf 1.0, 16 lanes\n");
    let graph_names: Vec<String> = GRAPH_LAYOUTS.iter().map(|l| l.to_string()).collect();
    let vertex_zipf = Zipf::new(1 << 16, 1.0);
    let graphs: Vec<Graph> = (0..SEEDS)
        .map(|seed| Graph::power_law(1 << 16, 1 << 20, 1.0, 100 + seed))
        .collect();
    for regime in &regimes {
        // Pre-registered: an edge costs what a cell of a whole-entity read
        // costs. Exploratory, added after the first run: an edge costs what a
        // cell of a column scan costs, since a neighbour list is a slice.
        for (label, per_edge) in [
            ("pre-registered, b per edge", regime.costs.b),
            (
                "exploratory, not pre-registered, b_scan per edge",
                regime.costs.b_scan,
            ),
        ] {
            println!("### Regime {}, {label}\n", regime.name);
            let costs = Costs {
                b: per_edge,
                ..regime.costs
            };
            // Each seed has its own graph: results are per (layout, seed).
            let jobs = GRAPH_LAYOUTS.len() * graphs.len();
            let flat = parallel(jobs, |i| {
                let (layout, seed) = (GRAPH_LAYOUTS[i / graphs.len()], i % graphs.len());
                let g = &graphs[seed];
                let model = Model::graph(g, layout, 16);
                let stream = graph_stream(seed as u64, g, &vertex_zipf);
                (
                    max_rate(&model, &costs, &stream),
                    idle_p99(&model, &costs, &stream),
                )
            });
            let r: Vec<Vec<f64>> = flat
                .chunks(graphs.len())
                .map(|c| c.iter().map(|x| x.0).collect())
                .collect();
            if r.iter().flatten().all(|&x| x == 0.0) {
                println!(
                    "No placement meets the {} target at any rate. Read p99 with no queueing:\n",
                    dur(costs.slo)
                );
                println!("| placement | read p99, no queueing |");
                println!("|---|---|");
                for (name, c) in graph_names.iter().zip(flat.chunks(graphs.len())) {
                    let idle: Vec<f64> = c.iter().map(|x| x.1).collect();
                    println!("| {name} | {} |", dur(median(&idle)));
                }
                println!();
            } else {
                detail_table(&graph_names, &r, "by source");
            }
        }
    }

    println!("## Verdict\n");
    println!(
        "Highest rate within the target on the primary workload, ÷ by row:
"
    );
    header("regime", &names);
    let diagonal = Layout::ALL
        .iter()
        .position(|&l| l == Layout::Engine(Placement::Diagonal))
        .expect("the diagonal is measured");
    for (name, ratios) in &verdict {
        let cells: Vec<String> = ratios.iter().map(|x| format!("{x:.2}×")).collect();
        println!("| {name} | {} |", cells.join(" | "));
    }
    let pass = verdict.iter().any(|v| v.1[diagonal] >= KILL);
    println!(
        "\nKill criterion (diagonal ≥ {KILL}× by row on the primary workload in regime A or B): **{}**.\n",
        if pass { "met" } else { "not met" }
    );
    println!("Run time: {}.", dur(started.elapsed().as_secs_f64() * 1e6));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two customers of three cells and two scan columns, by hand.
    fn tiny() -> Cells {
        let cells = vec![
            (0, 0, Shape::Table),
            (0, 1, Shape::Table),
            (0, 2, Shape::Json),
            (1, 0, Shape::Table),
            (1, 1, Shape::Table),
            (1, 2, Shape::Json),
        ];
        Cells {
            cells,
            rows: 2,
            customers: vec![0, 1],
            live: vec![2],
            scans: vec![Some(0), None],
            aggregates: 1,
        }
    }

    fn costs() -> Costs {
        Costs {
            o: 1.0,
            b: 2.0,
            b_scan: 0.5,
            w: 3.0,
            latency: 10.0,
            slo: 100.0,
        }
    }

    #[test]
    fn every_placement_keeps_every_cell() {
        let data = tiny();
        for layout in Layout::ALL {
            let m = Model::place(&data, layout, 4);
            for r in 0..2 {
                let cells: u32 = m.rows.get(r).iter().map(|x| x.1).sum();
                assert_eq!(cells, 3, "{layout}");
            }
            let scan: u32 = m.scans.get(0).iter().map(|x| x.1).sum();
            assert_eq!(scan, 2, "{layout}");
            assert!(m.scans.get(1).is_empty());
        }
        let by_row = Model::place(&data, Layout::Engine(Placement::ByRow), 4);
        assert_eq!(by_row.rows.get(1), &[(1, 3)]);
        let diag = Model::place(&data, Layout::Engine(Placement::Diagonal), 4);
        assert_eq!(diag.rows.get(1), &[(1, 1), (2, 1), (3, 1)]);
        assert_eq!(diag.writes, vec![2, 3]);
        let by_col = Model::place(&data, Layout::ByColumn, 4);
        assert_eq!(by_col.scans.get(0), &[(0, 2)]);
    }

    #[test]
    fn a_grid_spans_side_lanes_and_a_hash_spans_them_all() {
        let lanes_of = |layout: Layout, cells: &mut dyn Iterator<Item = (RowId, ColumnId)>| {
            let mut counts = vec![0usize; 16];
            for (r, c) in cells {
                counts[layout.lane(16, r, c, Shape::Table)] += 1;
            }
            counts
        };
        let used = |c: &[usize]| c.iter().filter(|&&n| n > 0).count();
        let row = lanes_of(Layout::Grid2D, &mut (0..64).map(|c| (5, c)));
        let col = lanes_of(Layout::Grid2D, &mut (0..64).map(|r| (r, 7)));
        assert_eq!((used(&row), used(&col)), (4, 4));
        let row = lanes_of(Layout::Hashed, &mut (0..4000).map(|c| (5, c)));
        assert_eq!(used(&row), 16);
        assert!(row.iter().all(|&n| (160..=340).contains(&n)), "{row:?}");
    }

    #[test]
    fn a_lone_read_costs_its_slowest_lane_plus_latency() {
        let data = tiny();
        let k = costs();
        let stream = |op| Stream {
            ops: vec![op; WARMUP + 1],
            gaps: vec![1.0; WARMUP + 1],
        };
        let by_row = Model::place(&data, Layout::Engine(Placement::ByRow), 4);
        // Arrivals 1000 µs apart: no queueing. One lane, three cells.
        let p = read_p99(&by_row, &k, &stream(Op::Read(0)), 1e-3);
        assert_eq!(p, 10.0 + 1.0 + 3.0 * 2.0);
        let diag = Model::place(&data, Layout::Engine(Placement::Diagonal), 4);
        let p = read_p99(&diag, &k, &stream(Op::Read(0)), 1e-3);
        assert_eq!(p, 10.0 + 1.0 + 2.0);
    }

    #[test]
    fn a_busy_lane_queues_its_requests() {
        let data = tiny();
        let k = Costs {
            latency: 0.0,
            ..costs()
        };
        let m = Model::place(&data, Layout::Engine(Placement::ByRow), 4);
        // Reads of customer 0 arrive every 1 µs and each costs 7 µs on lane 0:
        // the n-th waits 6·n µs. The rate is over and the search must say so.
        let s = Stream {
            ops: vec![Op::Read(0); WARMUP + 1000],
            gaps: vec![1.0; WARMUP + 1000],
        };
        assert!(read_p99(&m, &k, &s, 1.0) > k.slo);
        let rate = max_rate(&m, &k, &s);
        // Ideal: lane 0 serves one read per 7 µs; by row uses one of 4 lanes.
        assert!(rate <= 1e6 / 7.0 * 4.0 + 1.0);
        assert!(rate > 1e6 / 7.0 * 0.99, "{rate}");
        assert!(rate < 1e6 / 7.0 * 1.01, "{rate}");
    }

    #[test]
    fn spreading_a_hot_entity_raises_the_rate() {
        // One hot customer: by row serves it on one lane; the diagonal on three.
        let data = tiny();
        let k = Costs {
            o: 0.1,
            latency: 0.0,
            ..costs()
        };
        let mut rng = Rng::new(3);
        let ops = WARMUP + 20_000;
        let s = Stream {
            ops: vec![Op::Read(0); ops],
            gaps: (0..ops).map(|_| gap(&mut rng)).collect(),
        };
        let by_row = Model::place(&data, Layout::Engine(Placement::ByRow), 4);
        let diag = Model::place(&data, Layout::Engine(Placement::Diagonal), 4);
        let (r, d) = (max_rate(&by_row, &k, &s), max_rate(&diag, &k, &s));
        assert!(d > 2.0 * r, "by row {r}, diagonal {d}");
    }

    #[test]
    fn graph_models_count_every_edge_both_ways() {
        let g = Graph::power_law(1 << 10, 10_000, 1.0, 1);
        for layout in GRAPH_LAYOUTS {
            let m = Model::graph(&g, layout, 16);
            let total = |spans: &Spans| -> u32 {
                (0..g.vertices as u32)
                    .flat_map(|v| spans.get(v).iter().map(|x| x.1))
                    .sum()
            };
            assert_eq!(total(&m.rows) as usize, g.edges.len(), "{layout}");
            assert_eq!(total(&m.ins) as usize, g.edges.len(), "{layout}");
        }
    }

    #[test]
    fn streams_are_reproducible_and_mixed() {
        let zipf = Zipf::new(1000, 1.0);
        let a = memory_stream(1, &zipf, 1000, 3, 0.01);
        let b = memory_stream(1, &zipf, 1000, 3, 0.01);
        assert_eq!(a.gaps, b.gaps);
        let count = |f: fn(&Op) -> bool| a.ops.iter().filter(|o| f(o)).count() as f64;
        let n = a.ops.len() as f64;
        assert!((count(|o| matches!(o, Op::Read(_))) / n - 0.495).abs() < 0.01);
        assert!((count(|o| matches!(o, Op::Scan(_))) / n - 0.01).abs() < 0.002);
        let mean = a.gaps.iter().sum::<f64>() / n;
        assert!((mean - 1.0).abs() < 0.01);
    }
}
