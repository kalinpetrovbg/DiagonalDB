//! Phase 0 experiment: is a diagonal layout better than row and column layouts?
//!
//! ```text
//! cargo run --release -p diagonal-bench            # simulator + real executor
//! cargo run --release -p diagonal-bench -- sim     # simulator only
//! cargo run --release -p diagonal-bench -- real    # real executor only
//! cargo run --release -p diagonal-bench -- bands   # banded diagonal, simulator
//! cargo run --release -p diagonal-bench -- bands-real # banded diagonal, real executor
//! cargo run --release -p diagonal-bench -- qd      # NVMe lanes with queue depth
//! cargo run --release -p diagonal-bench -- failover # reads and rebuild with dead lanes
//! cargo run --release -p diagonal-bench -- parity2  # row, column and row+column parity
//! cargo run --release -p diagonal-bench -- writes   # ingest cost of each redundancy scheme
//! cargo run --release -p diagonal-bench -- graph    # power-law graph as an entity x entity matrix
//! cargo run --release -p diagonal-bench -- engine   # the real storage engine on scalar data
//! cargo run --release -p diagonal-bench -- paired   # pair reconciliation under different placements
//! cargo run --release -p diagonal-bench -- paired-placement # mixed reads and writes with reconciliation
//! cargo run --release -p diagonal-bench -- paired-placement --contention # compare commit stages with and without readers
//! cargo run --release -p diagonal-bench -- paired-pressure 101 independent sync # one isolated Linux CPU trial
//! cargo run --release -p diagonal-bench -- paired-sync # profile synchronized group commits
//! cargo run --release -p diagonal-bench -- capacity 1 # one million paired reports on Linux
//! cargo run --release -p diagonal-bench -- interchange # replay public hourly electricity reports
//! cargo run --release -p diagonal-bench -- pilot    # replay warehouse statements and check the index
//! cargo run --release -p diagonal-bench -- density  # paired read costs at different mismatch rates (CSV)
//! cargo run --release -p diagonal-bench -- density --snapshot # compare the native and two-call scans
//! cargo run --release -p diagonal-bench -- density --policy # test a read policy on different store states
//! cargo run --release -p diagonal-bench -- hot      # many writers on a few hot entities
//! cargo run --release -p diagonal-bench -- placement # Phase 1f: does the diagonal earn its place?
//! cargo run --release -p diagonal-bench -- --quick # smaller runs
//! ```
//!
//! The density and paired-placement experiments print CSV.

mod capacity;
mod density_policy;
mod engine;
mod fault;
mod graph;
mod hot;
mod interchange;
mod operator_workflow;
mod paired;
mod paired_placement;
mod phase0d;
mod pilot;
mod placement;
mod real;
mod sim;
mod workload;
mod writes;

use std::sync::Arc;

use diagonal_core::{LayoutKind, Shape, Table};
use sim::CostModel;
use workload::{generate, Workload};

pub(crate) const COST_MODELS: [CostModel; 4] = [
    CostModel {
        name: "in-memory, lane = CPU core",
        request_us: 0.5,
        run_us: 0.08,
        byte_us: 0.0001,
        cell_bytes: 8.0,
    },
    CostModel {
        name: "lane = NVMe drive",
        request_us: 5.0,
        run_us: 80.0,
        byte_us: 0.0005,
        cell_bytes: 8.0,
    },
    CostModel {
        name: "lane = cluster node (8-byte cells)",
        request_us: 100.0,
        run_us: 0.08,
        byte_us: 0.001,
        cell_bytes: 8.0,
    },
    CostModel {
        name: "lane = cluster node (4 KB cells)",
        request_us: 100.0,
        run_us: 0.08,
        byte_us: 0.001,
        cell_bytes: 4096.0,
    },
];

fn workloads(scale: usize) -> Vec<(Workload, usize)> {
    vec![
        (Workload::PointUniform, 200_000 / scale),
        (Workload::PointZipf, 200_000 / scale),
        (Workload::ScanUniform, 2_000 / scale),
        (Workload::ScanHot, 2_000 / scale),
        (
            Workload::Mixed {
                scan_fraction: 0.01,
            },
            100_000 / scale,
        ),
    ]
}

pub(crate) fn rate(x: f64) -> String {
    if x >= 1e6 {
        format!("{:.2}M/s", x / 1e6)
    } else if x >= 1e3 {
        format!("{:.1}k/s", x / 1e3)
    } else {
        format!("{x:.0}/s")
    }
}

pub(crate) fn dur(us: f64) -> String {
    if us.is_nan() {
        "-".into()
    } else if us < 1e3 {
        format!("{us:.1}µs")
    } else if us < 1e6 {
        format!("{:.2}ms", us / 1e3)
    } else {
        format!("{:.2}s", us / 1e6)
    }
}

fn header(kinds: &[LayoutKind]) {
    let names: Vec<String> = kinds.iter().map(|k| k.name()).collect();
    println!("| workload | {} |", names.join(" | "));
    println!("|---|{}", "---|".repeat(names.len()));
}

fn run_sim(scale: usize) {
    let shape = Shape::new(1 << 20, 16, 8).unwrap();
    let clients = 32;
    println!("## Simulator\n");
    println!(
        "{} rows × {} columns over {} lanes, {clients} concurrent clients. \
         Each cell: throughput, p99 latency, lane imbalance (busiest lane ÷ average; 1.00 = perfectly even). \
         In the mixed workload the latency is the p99 of the point reads, the ones a user waits for.\n",
        shape.rows, shape.cols, shape.lanes
    );
    for cost in &COST_MODELS {
        println!("### {}\n", cost.name);
        header(&LayoutKind::ALL);
        for (wl, count) in workloads(scale) {
            let ops = generate(wl, shape, count, 42);
            let cells: Vec<String> = LayoutKind::ALL
                .iter()
                .map(|&kind| {
                    let r = sim::simulate(kind, shape, cost, clients, &ops);
                    let p99 = if ops.iter().any(|o| matches!(o, workload::Op::Row(_))) {
                        r.point_p99_us
                    } else {
                        r.scan_p99_us
                    };
                    format!(
                        "{} · p99 {} · {:.2}×",
                        rate(r.ops_per_sec),
                        dur(p99),
                        r.lane_imbalance
                    )
                })
                .collect();
            println!("| {} | {} |", wl.name(), cells.join(" | "));
        }
        println!();
    }

    let cost = &COST_MODELS[2];
    let wl = Workload::Mixed {
        scan_fraction: 0.01,
    };
    println!(
        "### Scaling: mixed workload, {}, throughput by lane count\n",
        cost.name
    );
    println!(
        "| lanes | {} |",
        LayoutKind::ALL.map(|k| k.name()).join(" | ")
    );
    println!("|---|{}", "---|".repeat(LayoutKind::ALL.len()));
    for lanes in [1, 2, 4, 8, 16, 32] {
        let shape = Shape::new(1 << 20, 16, lanes).unwrap();
        let ops = generate(wl, shape, 100_000 / scale, 7);
        let cells: Vec<String> = LayoutKind::ALL
            .iter()
            .map(|&kind| {
                let r = sim::simulate(kind, shape, cost, clients, &ops);
                format!("{} · p99 {}", rate(r.ops_per_sec), dur(r.point_p99_us))
            })
            .collect();
        println!("| {lanes} | {} |", cells.join(" | "));
    }
    println!();
}

fn run_real(kinds: &[LayoutKind], wls: Vec<(Workload, usize)>) {
    let shape = Shape::new(1 << 20, 16, 8).unwrap();
    let clients = 16;
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    println!("## Real executor (one OS thread per lane)\n");
    println!(
        "{} rows × {} columns of u64 ({} MB) over {} lane threads, {clients} client threads, {cores} logical CPUs. \
         Each cell: throughput, p99 latency (point reads where present, otherwise scans).\n",
        shape.rows,
        shape.cols,
        shape.rows * shape.cols * 8 / (1 << 20),
        shape.lanes
    );
    let mut results: Vec<Vec<String>> = vec![Vec::new(); wls.len()];
    let mut checksums: Vec<Vec<u64>> = vec![Vec::new(); wls.len()];
    for &kind in kinds {
        let table = Arc::new(Table::build(kind, shape, |r, c| {
            (r as u64).wrapping_mul(31).wrapping_add(c as u64)
        }));
        let exec = real::Executor::new(table);
        for (i, &(wl, count)) in wls.iter().enumerate() {
            let ops = generate(wl, shape, count, 42);
            let _warmup = real::run(&exec, clients, &ops[..ops.len().min(1000)]);
            let r = real::run(&exec, clients, &ops);
            let p99 = if r.point_p99_us.is_nan() {
                r.scan_p99_us
            } else {
                r.point_p99_us
            };
            results[i].push(format!("{} · p99 {}", rate(r.ops_per_sec), dur(p99)));
            checksums[i].push(r.checksum);
        }
    }
    header(kinds);
    for (i, (wl, _)) in wls.iter().enumerate() {
        println!("| {} | {} |", wl.name(), results[i].join(" | "));
    }
    let consistent = checksums.iter().all(|c| c.windows(2).all(|w| w[0] == w[1]));
    println!(
        "\nAll layouts returned identical results: {}\n",
        if consistent { "yes" } else { "NO" }
    );
}

/// Layouts compared in the banded-diagonal experiment: the row store for
/// reference, then the dial from k = 1 (sharded column store) to k = lanes
/// (pure diagonal).
fn band_kinds(lanes: usize) -> Vec<LayoutKind> {
    let mut v = vec![LayoutKind::RowPartitioned];
    v.extend(
        (1..=lanes)
            .filter(|k| lanes.is_multiple_of(*k))
            .map(LayoutKind::Banded),
    );
    v
}

fn run_bands(scale: usize) {
    let shape = Shape::new(1 << 20, 16, 8).unwrap();
    let kinds = band_kinds(shape.lanes);
    let wls = [
        (Workload::PointZipf, 100_000 / scale),
        (Workload::ScanUniform, 2_000 / scale),
        (
            Workload::Mixed {
                scan_fraction: 0.01,
            },
            100_000 / scale,
        ),
        (
            Workload::Mixed {
                scan_fraction: 0.001,
            },
            100_000 / scale,
        ),
    ];
    println!("## Banded diagonal: sweeping the band width k\n");
    println!(
        "{} rows × {} columns over {} lanes. `banded k=1` is the sharded column store, \
         `banded k={}` the pure diagonal. Each cell: throughput · p99 latency \
         (of point reads where present, otherwise of scans). \
         Light load = 1 client (latency matters), heavy load = 32 clients (throughput matters).\n",
        shape.rows, shape.cols, shape.lanes, shape.lanes
    );
    for cost in &COST_MODELS {
        println!("### {}\n", cost.name);
        header(&kinds);
        for (wl, count) in wls {
            let ops = generate(wl, shape, count, 42);
            for (load, clients) in [("light", 1), ("heavy", 32)] {
                let ops = if clients == 1 {
                    &ops[..ops.len().min(20_000)]
                } else {
                    &ops[..]
                };
                let cells: Vec<String> = kinds
                    .iter()
                    .map(|&kind| {
                        let r = sim::simulate(kind, shape, cost, clients, ops);
                        let p99 = if r.point_p99_us.is_nan() {
                            r.scan_p99_us
                        } else {
                            r.point_p99_us
                        };
                        format!("{} · p99 {}", rate(r.ops_per_sec), dur(p99))
                    })
                    .collect();
                println!("| {}, {load} load | {} |", wl.name(), cells.join(" | "));
            }
        }
        println!();
    }
}

/// Phase 0c: NVMe lanes that serve many reads at once (queue depth).
fn run_queue_depth(scale: usize) {
    let shape = Shape::new(1 << 20, 16, 8).unwrap();
    let kinds = band_kinds(shape.lanes);
    println!("## Seek-bound lanes with internal parallelism (NVMe queue depth)\n");
    println!(
        "{} rows × {} columns over {} drives. Each drive: 5µs per request, 80µs per random read, \
         `queue depth` reads in flight at once, 2 GB/s shared transfer. \
         Each cell: throughput · p99 latency (of point reads where present, otherwise of scans).\n",
        shape.rows, shape.cols, shape.lanes
    );
    let wls = [
        (Workload::PointZipf, 50_000 / scale),
        (Workload::ScanUniform, 1_000 / scale),
        (
            Workload::Mixed {
                scan_fraction: 0.01,
            },
            50_000 / scale,
        ),
    ];
    for qd in [1, 4, 16, 64] {
        let model = sim::DeviceModel {
            request_us: 5.0,
            io_us: 80.0,
            byte_us: 0.0005,
            cell_bytes: 8.0,
            queue_depth: qd,
        };
        println!("### queue depth {qd}\n");
        header(&kinds);
        for (wl, count) in wls {
            let ops = generate(wl, shape, count, 42);
            for (load, clients) in [("light", 1), ("heavy", 32)] {
                let ops = if clients == 1 {
                    &ops[..ops.len().min(5_000)]
                } else {
                    &ops[..]
                };
                let cells: Vec<String> = kinds
                    .iter()
                    .map(|&kind| {
                        let r = sim::simulate_device(kind, shape, &model, clients, ops);
                        let p99 = if r.point_p99_us.is_nan() {
                            r.scan_p99_us
                        } else {
                            r.point_p99_us
                        };
                        format!("{} · p99 {}", rate(r.ops_per_sec), dur(p99))
                    })
                    .collect();
                println!("| {}, {load} load | {} |", wl.name(), cells.join(" | "));
            }
        }
        println!();
    }
}

/// Phase 0f: what each redundancy scheme costs on the write path.
fn run_writes() {
    use fault::Scheme;
    let cluster = writes::Cluster {
        lanes: 8,
        disk_gb_s: 1.0,
        net_gb_s: 1.25,
        wal_copies: 3,
    };
    let schemes = [
        Scheme::Replicated { copies: 3 },
        Scheme::ColParity { k: 4, ks: 4, ps: 2 },
        Scheme::RowColParity {
            k: 4,
            p: 2,
            ks: 4,
            ps: 2,
        },
    ];
    println!("## Write path: ingest cost per redundancy scheme\n");
    println!(
        "{} lanes, {} GB/s disk and {} GB/s network per lane, WAL replicated {}× with Raft. \
         Each cell: disk bytes per user byte · network bytes per user byte · sustained ingest (bottleneck).\n",
        cluster.lanes, cluster.disk_gb_s, cluster.net_gb_s, cluster.wal_copies
    );
    let rewrites = [0, 1, 3];
    println!(
        "| scheme | storage | {} |",
        rewrites
            .iter()
            .map(|c| format!("sealed once, {c} compaction rewrites"))
            .collect::<Vec<_>>()
            .join(" | ")
    );
    println!("|---|---|{}", "---|".repeat(rewrites.len()));
    for scheme in schemes {
        let cells: Vec<String> = rewrites
            .iter()
            .map(|&c| {
                let w = writes::write_cost(scheme, cluster, c);
                format!(
                    "{:.2} · {:.2} · {:.2} GB/s ({})",
                    w.disk_per_byte,
                    w.net_per_byte,
                    w.ingest_gb_s,
                    if w.bound_by_disk { "disk" } else { "network" }
                )
            })
            .collect();
        println!(
            "| {} | {:.2}× | {} |",
            scheme.name(),
            scheme.storage_overhead(),
            cells.join(" | ")
        );
    }
    println!();
}

/// Phase 0g: a power-law graph stored as an entity × entity matrix.
fn run_graph(scale: usize) {
    use graph::{Graph, GraphLayout, Placed};
    use workload::{Op, Rng, Zipf};
    let vertices = 1 << 16;
    let lanes = 16;
    let clients = 32;
    let g = Graph::power_law(vertices, (1 << 20) / scale.min(4), 1.0, 11);
    let layouts = [
        GraphLayout::BySource,
        GraphLayout::ByDestination,
        GraphLayout::Grid2D,
        GraphLayout::Banded(4),
        GraphLayout::Diagonal,
    ];
    let count = 50_000 / scale;
    let zipf = Zipf::new(vertices, 1.0);
    let mut rng = Rng::new(21);
    let hot_out: Vec<Op> = (0..count)
        .map(|_| Op::Row(g.source_of_rank(zipf.sample(&mut rng))))
        .collect();
    let hot_in: Vec<Op> = (0..count)
        .map(|_| Op::Scan(g.destination_of_rank(zipf.sample(&mut rng))))
        .collect();
    let hot_mixed: Vec<Op> = (0..count)
        .map(|_| {
            if rng.unit() < 0.5 {
                Op::Row(g.source_of_rank(zipf.sample(&mut rng)))
            } else {
                Op::Scan(g.destination_of_rank(zipf.sample(&mut rng)))
            }
        })
        .collect();
    let uniform_mixed: Vec<Op> = (0..count)
        .map(|_| {
            let v = rng.below(vertices);
            if rng.unit() < 0.5 {
                Op::Row(v)
            } else {
                Op::Scan(v)
            }
        })
        .collect();
    let workloads: [(&str, &[Op]); 4] = [
        ("out-neighbours of popular vertices", &hot_out),
        ("in-neighbours of popular vertices", &hot_in),
        ("50/50 out and in, popular vertices", &hot_mixed),
        ("50/50 out and in, uniform vertices", &uniform_mixed),
    ];
    println!("## Graph: power-law edges as an entity × entity matrix\n");
    println!(
        "{vertices} vertices, {} edges (Zipf 1.0 for sources and destinations), {lanes} lanes, {clients} clients. \
         Queries pick vertices with the same popularity law. Each cell: throughput · p99 · lane imbalance.\n",
        g.edges.len()
    );
    let placed: Vec<Placed> = layouts.iter().map(|&l| Placed::new(&g, l, lanes)).collect();
    for cost in [&COST_MODELS[0], &COST_MODELS[2]] {
        println!("### {}\n", cost.name);
        println!(
            "| layout | storage skew | {} |",
            workloads
                .iter()
                .map(|w| w.0)
                .collect::<Vec<_>>()
                .join(" | ")
        );
        println!("|---|---|{}", "---|".repeat(workloads.len()));
        for (layout, p) in layouts.iter().zip(&placed) {
            let shape = diagonal_core::Shape::new(lanes, 1, lanes).unwrap();
            let cells: Vec<String> = workloads
                .iter()
                .map(|(_, ops)| {
                    let r = sim::simulate_with(shape, cost, clients, ops, 0.0, |op| {
                        Some(match *op {
                            Op::Row(u) => (p.out_work(u), false),
                            Op::Scan(v) => (p.in_work(v), false),
                        })
                    })
                    .result;
                    let p99 = r.point_p99_us.max(if r.scan_p99_us.is_nan() {
                        0.0
                    } else {
                        r.scan_p99_us
                    });
                    format!(
                        "{} · p99 {} · {:.2}×",
                        rate(r.ops_per_sec),
                        dur(p99),
                        r.lane_imbalance
                    )
                })
                .collect();
            println!(
                "| {layout} | {:.2}× | {} |",
                p.storage_imbalance(),
                cells.join(" | ")
            );
        }
        println!();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "operator-workflow") {
        operator_workflow::run().expect("operator benchmark");
        return;
    }
    if args.first().is_some_and(|arg| arg == "interchange") {
        interchange::run();
        return;
    }
    if args.first().is_some_and(|arg| arg == "pilot") {
        if let Err(e) = pilot::run(&args[1..]) {
            eprintln!("pilot: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "paired-pressure") {
        if let Err(e) = paired_placement::pressure::run(&args[1..]) {
            eprintln!("paired-pressure: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "capacity") {
        if let Err(e) = capacity::run(&args[1..]) {
            eprintln!("capacity: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "paired-sync") {
        match &args[1..] {
            [] => paired_placement::sync::run(false),
            [flag] if flag == "--quick" => paired_placement::sync::run(true),
            [flag, rest @ ..] if flag == "--trial" => {
                if let Err(e) = paired_placement::sync::run_case(rest) {
                    eprintln!("paired-sync --trial: {e}");
                    std::process::exit(1);
                }
            }
            _ => {
                eprintln!("usage: paired-sync [--quick]");
                std::process::exit(1);
            }
        }
        return;
    }
    let has = |s: &str| args.iter().any(|a| a == s);
    let scale = if has("--quick") { 10 } else { 1 };
    if has("paired-placement") {
        paired_placement::run(has("--quick"), has("--contention"));
        return;
    }
    if has("density") {
        if has("--policy") {
            density_policy::run(has("--quick"));
        } else {
            paired::density(scale, has("--snapshot"));
        }
        return;
    }
    let any_mode = has("sim")
        || has("real")
        || has("bands")
        || has("bands-real")
        || has("qd")
        || has("failover")
        || has("parity2")
        || has("writes")
        || has("graph")
        || has("engine")
        || has("hot")
        || has("paired")
        || has("placement");
    if !any_mode || has("sim") {
        println!("# DiagonalDB phase 0 results\n");
        run_sim(scale);
    }
    if !any_mode || has("real") {
        run_real(&LayoutKind::ALL, workloads(scale));
    }
    if !any_mode || has("bands") {
        run_bands(scale);
    }
    if !any_mode || has("qd") {
        run_queue_depth(scale);
    }
    if !any_mode || has("failover") {
        phase0d::run(scale);
    }
    if !any_mode || has("parity2") {
        phase0d::run_0e(scale);
    }
    if !any_mode || has("writes") {
        run_writes();
    }
    if !any_mode || has("graph") {
        run_graph(scale);
    }
    if !any_mode || has("engine") {
        engine::run(scale);
    }
    if has("paired") {
        paired::run(scale);
    }
    if has("placement") {
        placement::run();
    }
    if has("hot") {
        hot::run(scale);
    }
    if !any_mode || has("bands-real") {
        let kinds = band_kinds(8);
        let wls = vec![
            (Workload::PointZipf, 200_000 / scale),
            (Workload::ScanUniform, 2_000 / scale),
            (
                Workload::Mixed {
                    scan_fraction: 0.01,
                },
                100_000 / scale,
            ),
        ];
        run_real(&kinds, wls);
    }
}
