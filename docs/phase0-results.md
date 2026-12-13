# Phase 0: does a diagonal layout beat rows and columns?

[Documentation](README.md) · [Earlier layout studies](README.md#earlier-layout-studies) · [Current engine](phase1-engine.md)

*Date: 2026-12-09 · Code: `crates/diagonal-core`, `crates/diagonal-bench`*

## Hypothesis

Row stores keep a row together; column stores (ClickHouse) keep a column
together. DiagonalDB places cell `(r, c)` on lane `(r + c) % lanes`, so every
lane holds a wrapped diagonal: cells of every row and every column. Inside a
lane the cells are grouped by column, so a column scan stays a contiguous
read.

Expected: reading a row and scanning a column both use all lanes, hot rows and
hot columns never pile up on one lane, and mixed (HTAP) workloads get better
throughput and tail latency than either classic layout.

## What was compared

| Layout | Cell `(r, c)` goes to lane | Inside a lane | Real-world analogue |
|---|---|---|---|
| row-partitioned | `r % lanes` | row-major | sharded PostgreSQL / MySQL |
| columnar-partitioned | `r % lanes` | column segments | sharded ClickHouse |
| column-per-lane | `c % lanes` | whole columns | pure vertical partitioning |
| **diagonal** | `(r + c) % lanes` | column segments | DiagonalDB |

![Which lane each cell goes to in four layouts](img/layouts.svg)

Workloads: point reads (whole row) with uniform and Zipf 0.99 keys, column
scans (`sum`) of a random column and of one hot column, and a mix of Zipf
point reads with 1% column scans.

Two methods:

1. **Simulator.** Each lane is a FIFO server. A request costs
   `request + runs × run + bytes × byte`. Four cost models: CPU cores, NVMe
   drives, cluster nodes with 8-byte cells, cluster nodes with 4 KB cells.
   32 closed-loop clients.
2. **Real executor.** One OS thread per lane, shared-nothing, reached through
   channels; 16 client threads; 128 MB table. Run in Docker (Linux, 4 CPUs).

All 11 correctness tests pass (placement is a bijection; rows, columns and
per-lane work match the logical table in all four layouts; the executor
returns the same answers as the table; all layouts produce identical
checksums).

## Results

Format: throughput · p99 latency · lane imbalance (busiest lane ÷ average;
1.00 = perfectly even). In the mixed workload, latency is that of the point
reads.

### Simulator: lane = CPU core

| workload | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| point reads, uniform | 12.01M/s · p99 8.9µs · 1.01× | 3.97M/s · p99 26.9µs · 1.01× | 1.51M/s · p99 21.2µs · 1.00× | 1.51M/s · p99 21.2µs · 1.00× |
| point reads, zipf 0.99 | 9.87M/s · p99 16.0µs · 1.37× | 3.26M/s · p99 48.4µs · 1.37× | 1.51M/s · p99 21.2µs · 1.00× | 1.51M/s · p99 21.2µs · 1.00× |
| column scans, uniform | 596/s · p99 53.71ms · 1.00× | 9.5k/s · p99 3.37ms · 1.00× | 8.4k/s · p99 10.07ms · 1.10× | 9.5k/s · p99 3.37ms · 1.00× |
| column scans, one hot column | 596/s · p99 53.71ms · 1.00× | 9.5k/s · p99 3.37ms · 1.00× | 1.2k/s · p99 26.86ms · 8.00× | 9.5k/s · p99 3.37ms · 1.00× |
| mixed: zipf points + 1% scans | 60.1k/s · p99 3.36ms · 1.00× | 744.9k/s · p99 221.6µs · 1.06× | 141.4k/s · p99 860.0µs · 1.08× | 590.1k/s · p99 230.7µs · 1.00× |

### Simulator: lane = NVMe drive

| workload | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| point reads, uniform | 83.7k/s · p99 1.28ms · 1.01× | 5.5k/s · p99 19.28ms · 1.01× | 6.1k/s · p99 5.28ms · 1.00× | 6.1k/s · p99 5.28ms · 1.00× |
| point reads, zipf 0.99 | 68.8k/s · p99 2.30ms · 1.37× | 4.6k/s · p99 34.70ms · 1.37× | 6.1k/s · p99 5.28ms · 1.00× | 6.1k/s · p99 5.28ms · 1.00× |
| column scans, uniform | 118/s · p99 271.16ms · 1.00× | 1.6k/s · p99 19.50ms · 1.00× | 1.7k/s · p99 51.35ms · 1.10× | 1.6k/s · p99 19.50ms · 1.00× |
| column scans, one hot column | 118/s · p99 271.16ms · 1.00× | 1.6k/s · p99 19.50ms · 1.00× | 234/s · p99 136.94ms · 8.00× | 1.6k/s · p99 19.50ms · 1.00× |
| mixed: zipf points + 1% scans | 10.2k/s · p99 17.46ms · 1.04× | 4.5k/s · p99 34.02ms · 1.35× | 5.7k/s · p99 9.39ms · 1.00× | **5.9k/s · p99 6.17ms · 1.00×** |

### Simulator: lane = cluster node, 8-byte cells

| workload | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| point reads, uniform | 71.1k/s · p99 1.50ms · 1.01× | 70.2k/s · p99 1.52ms · 1.01× | 10.0k/s · p99 3.21ms · 1.00× | 10.0k/s · p99 3.21ms · 1.00× |
| point reads, zipf 0.99 | 58.4k/s · p99 2.71ms · 1.37× | 57.7k/s · p99 2.74ms · 1.37× | 10.0k/s · p99 3.21ms · 1.00× | 10.0k/s · p99 3.21ms · 1.00× |
| column scans, uniform | 59/s · p99 540.07ms · 1.00× | 871/s · p99 36.76ms · 1.00× | 835/s · p99 101.86ms · 1.10× | 871/s · p99 36.76ms · 1.00× |
| column scans, one hot column | 59/s · p99 540.07ms · 1.00× | 871/s · p99 36.76ms · 1.00× | 118/s · p99 271.64ms · 8.00× | 871/s · p99 36.76ms · 1.00× |
| mixed: zipf points + 1% scans | 5.5k/s · p99 34.36ms · 1.03× | 35.1k/s · p99 4.22ms · 1.19× | 6.8k/s · p99 11.59ms · 1.01× | 9.0k/s · p99 5.30ms · 1.00× |

### Simulator: lane = cluster node, 4 KB cells

| workload | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| point reads, uniform | 43.0k/s · p99 2.48ms · 1.01× | 42.7k/s · p99 2.50ms · 1.01× | 9.2k/s · p99 3.47ms · 1.00× | 9.2k/s · p99 3.47ms · 1.00× |
| point reads, zipf 0.99 | 35.3k/s · p99 4.47ms · 1.37× | 35.1k/s · p99 4.50ms · 1.37× | 9.2k/s · p99 3.47ms · 1.00× | 9.2k/s · p99 3.47ms · 1.00× |
| column scans, uniform | 0/s · p99 274.88s · 1.00× | 2/s · p99 17.18s · 1.00× | 2/s · p99 51.54s · 1.10× | 2/s · p99 17.18s · 1.00× |
| column scans, one hot column | 0/s · p99 274.88s · 1.00× | 2/s · p99 17.18s · 1.00× | 0/s · p99 137.44s · 8.00× | 2/s · p99 17.18s · 1.00× |
| mixed: zipf points + 1% scans | 12/s · p99 17.18s · 1.00× | 188/s · p99 1.07s · 1.00× | 30/s · p99 4.30s · 1.13× | 185/s · p99 1.08s · 1.00× |

### Simulator: mixed workload on cluster nodes, by lane count

| lanes | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| 1 | 665/s · p99 271.64ms | 5.3k/s · p99 20.02ms | 5.3k/s · p99 20.02ms | 5.3k/s · p99 20.02ms |
| 2 | 1.3k/s · p99 136.72ms | 10.3k/s · p99 10.92ms | 6.0k/s · p99 19.90ms | 6.9k/s · p99 11.61ms |
| 4 | 2.6k/s · p99 68.91ms | 19.3k/s · p99 6.05ms | 6.4k/s · p99 16.88ms | 8.2k/s · p99 7.41ms |
| 8 | 5.2k/s · p99 34.56ms | 34.3k/s · p99 4.36ms | 6.7k/s · p99 11.59ms | 9.0k/s · p99 5.30ms |
| 16 | 10.0k/s · p99 17.48ms | 55.2k/s · p99 3.48ms | 6.9k/s · p99 11.59ms | 9.5k/s · p99 4.25ms |
| 32 | 18.6k/s · p99 10.31ms | 79.0k/s · p99 2.96ms | 6.9k/s · p99 11.59ms | 16.9k/s · p99 3.33ms |

### Real executor (8 lane threads, 4 CPUs, Docker)

| workload | row-partitioned | columnar-partitioned | column-per-lane | diagonal |
|---|---|---|---|---|
| point reads, uniform | 176.5k/s · p99 361.0µs | 180.4k/s · p99 358.7µs | 27.1k/s · p99 2.05ms | 34.6k/s · p99 1.36ms |
| point reads, zipf 0.99 | 202.4k/s · p99 292.7µs | 170.7k/s · p99 447.0µs | 29.9k/s · p99 1.49ms | 44.9k/s · p99 1.09ms |
| column scans, uniform | 183/s · p99 112.29ms | 1.7k/s · p99 13.60ms | 1.8k/s · p99 22.56ms | 1.9k/s · p99 12.61ms |
| column scans, one hot column | 185/s · p99 130.68ms | 3.2k/s · p99 10.16ms | 1.8k/s · p99 9.63ms | 5.9k/s · p99 3.73ms |
| mixed: zipf points + 1% scans | 16.4k/s · p99 7.73ms | 73.4k/s · p99 1.23ms | 22.8k/s · p99 2.23ms | 37.4k/s · p99 1.39ms |

The 8 lane threads and 16 clients share 4 CPUs, so these numbers are noisy.
Columnar-partitioned and diagonal do exactly the same memory work for a column
scan, so the gap between them on the hot-column scan is noise, not a real
difference.

```mermaid
xychart-beta
    title "Point reads, uniform, in memory (M ops/s)"
    x-axis ["row-partitioned", "columnar-partitioned", "column-per-lane", "diagonal"]
    y-axis "M ops/s" 0 --> 13
    bar [12.01, 3.97, 1.51, 1.51]
```

```mermaid
xychart-beta
    title "Column scans, one hot column, in memory (k scans/s)"
    x-axis ["row-partitioned", "columnar-partitioned", "column-per-lane", "diagonal"]
    y-axis "k scans/s" 0 --> 10
    bar [0.6, 9.5, 1.2, 9.5]
```

```mermaid
xychart-beta
    title "Lane imbalance, hot column scans (busiest ÷ average)"
    x-axis ["row-partitioned", "columnar-partitioned", "column-per-lane", "diagonal"]
    y-axis "imbalance" 0 --> 9
    bar [1.0, 1.0, 8.0, 1.0]
```

## What the results say

1. **Scans: diagonal = the best column store.** Diagonal matches
   columnar-partitioned on every scan workload, as the design predicts: each
   lane reads one contiguous column segment. It is 8–16× faster than the row
   store, and it avoids the hot-column collapse of column-per-lane (imbalance
   8.00× there vs 1.00×).
2. **Perfect balance, always.** Diagonal is the only layout with imbalance
   1.00× in every workload. Zipf hot keys push the partitioned layouts to
   1.37×.
3. **Point reads: the pure diagonal loses badly.** Every row read fans out to
   `min(cols, lanes)` lanes and pays the per-request cost on each one. That
   costs 4–7× in throughput compared with a partitioned layout, which serves a
   row from one lane. Perfect balance does not make up for that: 1.37×
   imbalance on one request beats 1.00× balance on eight.
4. **Mixed workloads: a real win only where single reads are expensive.**
   With NVMe-like lanes (random I/O dominates), diagonal gives the best p99
   for point reads (6.17 ms vs 17.46 ms for rows and 34.02 ms for
   columnar-partitioned). On CPU cores and cluster nodes, columnar-partitioned
   wins on throughput with similar p99.
5. **Wide cells do not change the picture.** With 4 KB cells the transfer
   cost dominates and diagonal ties with columnar-partitioned.

## Verdict

The **pure** diagonal layout, `(r + c) % lanes`, is **not** better than a
ClickHouse-style columnar-partitioned layout in general. It equals it on
scans, guarantees perfect balance, and wins tail latency in one regime (mixed
workloads on drives), but the fan-out of every point read to every lane is too
expensive.

The idea is not dead. Its useful properties (column segments inside lanes,
balance under any skew) are real. The flaw is a single, measurable cost:
**fan-out width**.

## Next step: the banded diagonal

[Phase 0b](phase0b-results.md) tested a configurable fan-out. The original
proposal uses `k` for the number of lanes a row spans.

```
lane(r, c) = (r + (c mod k) * (lanes / k)) % lanes      -- one option to evaluate
```

- `k = 1` gives columnar-partitioned (a row lives on one lane).
- `k = lanes` gives the pure diagonal.
- `1 < k < lanes` gives a family in between: a row read touches only `k`
  lanes, a hot row is split over `k` lanes instead of one, and a column scan
  still uses every lane.

One layout family then covers row-like, column-like and diagonal behaviour,
and `k` can be chosen per table, or per segment by watching the workload
(Phase 0b). If a banded diagonal beats columnar-partitioned on the mixed
workloads, that is the result DiagonalDB is built on.

## How to reproduce

Windows Smart App Control blocks unsigned test binaries on the development
machine, so tests and benchmarks run in a Linux container:

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo test --workspace
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- sim
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- real --quick
```
