# Placement under independent lanes

[Documentation](README.md) · [Layout studies](README.md#earlier-layout-studies) · [Measured lane placement](paired-experiments.md#lane-placement)

The [simulator](../crates/diagonal-bench/src/placement.rs) estimates the
highest arrival rate that keeps read p99 below a target. It calibrates
costs from the [local engine](phase1-engine.md). For wall-clock measurements
of paired matrices use the [reconciliation benchmark](paired-matrix.md).
For the application-level effect of hub traffic on agent subscriptions,
see the separate [live delivery checks](agentbench.md#live-delivery).

```sh
cargo run --release --locked -p diagonal-bench -- placement
```

## Setup

The calibration creates 100,000 rows with four fixed fields and 16 frequently
updated fields. It measures whole-row reads, single-cell commits and a numeric
column scan. The model splits a read into fixed overhead per lane and work per
cell. Each independent lane serves a FIFO queue. A request completes at the
last participating lane plus the latency of the simulated network.

| Regime | Per-lane overhead | Added latency | Read p99 target |
|---|---|---|---|
| A, one shard per core | calibrated | 0 | 100 µs |
| B, cluster | 10 µs | 50 µs | 1 ms |

## Comparisons

The primary workload uses 16 lanes, a seeded Zipf distribution of customers,
and equal probabilities of a row read and a single-cell write. The six
placements are by row, by column, banded with `k = 4`, a two-dimensional
grid, a hash of the ordered cell coordinates and the pure diagonal.

The simulator varies popularity, overhead and lane count. It also runs a mix
with 0.1% column scans, and separately models the [power-law adjacency
matrix](phase0g-results.md). Each configuration reports results across seeds.
The target for the primary workload is a rate at least 1.5 times the by-row
rate in either regime.

The calibration includes local coordination in its per-cell and write costs.
Spreading these costs across simulated lanes can overestimate the benefit of
parallel execution. For a real deployment, measure the workload with the
intended lane hardware and access pattern.
