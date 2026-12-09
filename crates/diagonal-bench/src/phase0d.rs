//! Phase 0d and 0e reports: reads with dead lanes and rebuild cost, 3 copies
//! against parity in every row (0d) and in the column direction too (0e).

use diagonal_core::Shape;

use crate::fault::{self, Scheme};
use crate::workload::{generate, Op, Workload};
use crate::{dur, rate, sim, COST_MODELS};

pub fn run(scale: usize) {
    report(
        scale,
        &[
            Scheme::Replicated { copies: 3 },
            Scheme::RowParity { k: 4, p: 2 },
            Scheme::RowParity { k: 6, p: 2 },
        ],
    );
}

pub fn run_0e(scale: usize) {
    report(
        scale,
        &[
            Scheme::Replicated { copies: 3 },
            Scheme::RowParity { k: 4, p: 2 },
            Scheme::ColParity { k: 4, ks: 4, ps: 2 },
            Scheme::RowColParity {
                k: 4,
                p: 2,
                ks: 4,
                ps: 2,
            },
            Scheme::ColParity { k: 8, ks: 4, ps: 2 },
        ],
    );
}

fn report(scale: usize, schemes: &[Scheme]) {
    let shape = Shape::new(1 << 20, 16, 8).unwrap();
    let clients = 32;
    let states: [(&str, &[usize]); 3] = [
        ("healthy", &[]),
        ("1 lane down", &[0]),
        ("2 adjacent lanes down", &[0, 1]),
    ];
    let wls = [
        (Workload::PointZipf, 100_000 / scale),
        (
            Workload::Mixed {
                scan_fraction: 0.01,
            },
            100_000 / scale,
        ),
        (Workload::ScanUniform, 2_000 / scale),
    ];
    println!("## Failover: reads with dead lanes\n");
    println!(
        "{} rows × {} columns over {} lanes, {clients} clients. Every scheme survives any 2 lane failures. \
         A degraded read pays 2µs to decode. Each cell: throughput · p99 · lane imbalance \
         (busiest lane ÷ average over all lanes, dead ones included) · share of degraded reads.\n",
        shape.rows, shape.cols, shape.lanes
    );
    for cost in &COST_MODELS[2..] {
        println!("### {}\n", cost.name);
        let names: Vec<String> = wls.iter().map(|(w, _)| w.name()).collect();
        println!(
            "| scheme | storage | survives | state | {} |",
            names.join(" | ")
        );
        println!("|---|---|---|---|{}", "---|".repeat(names.len()));
        for &scheme in schemes {
            scheme.validate(shape).expect("valid scheme");
            for (state, down) in states {
                let mut dead = vec![false; shape.lanes];
                for &l in down {
                    dead[l] = true;
                }
                let cells: Vec<String> = wls
                    .iter()
                    .map(|&(wl, count)| {
                        let ops = generate(wl, shape, count, 42);
                        let r =
                            sim::simulate_with(shape, cost, clients, &ops, 2.0, |op| match *op {
                                Op::Row(row) => fault::row_plan(scheme, shape, row, &dead),
                                Op::Scan(c) => {
                                    fault::scan_plan(scheme, shape, c, &dead).map(|w| (w, false))
                                }
                            });
                        assert_eq!(r.unavailable, 0, "{scheme:?} {state}: data lost");
                        let p99 = if r.result.point_p99_us.is_nan() {
                            r.result.scan_p99_us
                        } else {
                            r.result.point_p99_us
                        };
                        format!(
                            "{} · p99 {} · {:.2}× · {:.0}%",
                            rate(r.result.ops_per_sec),
                            dur(p99),
                            r.result.lane_imbalance,
                            r.degraded_fraction * 100.0
                        )
                    })
                    .collect();
                println!(
                    "| {} | {:.2}× | {} lanes | {state} | {} |",
                    scheme.name(),
                    scheme.storage_overhead(),
                    scheme.tolerates(),
                    cells.join(" | ")
                );
            }
        }
        println!();
    }

    println!("### Rebuilding one lost lane (1 TB per lane, 1 GB/s read and write per lane)\n");
    println!(
        "| scheme | data read to rebuild | lanes it is read from | onto a dedicated replacement | spread over all survivors |"
    );
    println!("|---|---|---|---|---|");
    let lane_gb = 1000.0;
    for &scheme in schemes {
        let (factor, sources) = fault::rebuild_read_factor(scheme, shape);
        let read_time = factor * lane_gb / sources as f64;
        let dedicated = read_time.max(lane_gb);
        let spread = read_time.max(lane_gb / (shape.lanes - 1) as f64);
        println!(
            "| {} | {:.0} GB | {sources} | {:.0} min | {:.0} min |",
            scheme.name(),
            factor * lane_gb,
            dedicated / 60.0,
            spread / 60.0
        );
    }
    println!();
}
