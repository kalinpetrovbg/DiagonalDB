# Phase 0b: the banded diagonal

*Date: 2026-12-09 · Code: `LayoutKind::Banded(k)` in `crates/diagonal-core`, `bands` and `bands-real` modes in `crates/diagonal-bench`*

## Question

Phase 0 showed that the pure diagonal matches a sharded column store on
scans but loses on point reads, because every row read fans out to every
lane. Phase 0b makes the fan-out a parameter:

```
lane(r, c) = (r + (c mod k) * (lanes / k)) mod lanes      k divides lanes
```

`k = 1` is the sharded column store (ClickHouse-style), `k = lanes` is the
pure diagonal. Is there a `k` that beats the sharded column store?

Tests: 9 core tests pass, including new ones proving that `Banded(1)` places
every cell exactly like the sharded column store, `Banded(lanes)` exactly like
the pure diagonal, and that a banded row touches exactly `min(k, cols)` lanes
while every column still spreads evenly over all lanes.

## Results

8 lanes, 1,048,576 rows × 16 columns. Light load = 1 client (latency
matters); heavy load = 32 clients (throughput matters). Each cell:
throughput · p99 latency of point reads (of scans for the scan workload).

### Simulator: lane = CPU core

| workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|
| point reads, zipf, light | 1.69M/s · p99 0.6µs | 557.8k/s · p99 1.8µs | 872.3k/s · p99 1.1µs | 1.21M/s · p99 0.8µs | 1.51M/s · p99 0.7µs |
| point reads, zipf, heavy | 9.85M/s · p99 16.0µs | 3.26M/s · p99 48.4µs | 3.03M/s · p99 34.4µs | 2.32M/s · p99 26.3µs | 1.51M/s · p99 21.2µs |
| column scans, heavy | 596/s · p99 53.71ms | 9.5k/s · p99 3.37ms | 9.5k/s · p99 3.37ms | 9.5k/s · p99 3.37ms | 9.5k/s · p99 3.37ms |
| mixed 1% scans, light | 59.3k/s · p99 0.6µs | 357.4k/s · p99 1.8µs | 463.4k/s · p99 1.1µs | 544.1k/s · p99 0.8µs | 596.0k/s · p99 0.7µs |
| mixed 1% scans, heavy | 60.1k/s · p99 3.36ms | 744.9k/s · p99 221.6µs | 732.4k/s · p99 225.8µs | 682.1k/s · p99 229.0µs | 590.1k/s · p99 230.7µs |

### Simulator: lane = NVMe drive

| workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|
| point reads, zipf, light | 11.8k/s · p99 85.1µs | 778/s · p99 1.29ms | 1.6k/s · p99 645.0µs | 3.1k/s · p99 325.0µs | 6.1k/s · p99 165.0µs |
| point reads, zipf, heavy | 68.6k/s · p99 2.30ms | 4.5k/s · p99 34.70ms | 5.4k/s · p99 19.35ms | 5.9k/s · p99 10.40ms | 6.1k/s · p99 5.28ms |
| column scans, heavy | 118/s · p99 271.16ms | 1.6k/s · p99 19.50ms | 1.6k/s · p99 19.50ms | 1.6k/s · p99 19.50ms | 1.6k/s · p99 19.50ms |
| mixed 1% scans, light | 6.0k/s · p99 85.1µs | 782/s · p99 1.29ms | 1.6k/s · p99 645.0µs | 3.1k/s · p99 325.0µs | 5.9k/s · p99 165.0µs |
| mixed 1% scans, heavy | 10.2k/s · p99 17.46ms | 4.5k/s · p99 34.02ms | 5.3k/s · p99 19.35ms | 5.7k/s · p99 10.68ms | 5.9k/s · p99 6.17ms |

### Simulator: lane = cluster node, 8-byte cells

| workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|
| point reads, zipf, light | 10.0k/s · p99 100.2µs | 9.9k/s · p99 101.4µs | 9.9k/s · p99 100.7µs | 10.0k/s · p99 100.4µs | 10.0k/s · p99 100.2µs |
| point reads, zipf, heavy | 58.3k/s · p99 2.71ms | 57.6k/s · p99 2.74ms | 34.5k/s · p99 3.02ms | 19.0k/s · p99 3.21ms | 10.0k/s · p99 3.21ms |
| mixed 1% scans, heavy | 5.5k/s · p99 34.36ms | 35.1k/s · p99 4.22ms | 25.0k/s · p99 4.37ms | 15.8k/s · p99 4.81ms | 9.0k/s · p99 5.30ms |

### Simulator: lane = cluster node, 4 KB cells (embeddings, documents)

| workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|
| point reads, zipf, light | 6.0k/s · p99 165.6µs | 6.0k/s · p99 166.8µs | 7.5k/s · p99 133.4µs | 8.6k/s · p99 116.7µs | 9.2k/s · p99 108.4µs |
| point reads, zipf, heavy | 35.3k/s · p99 4.47ms | 35.0k/s · p99 4.50ms | 26.0k/s · p99 4.00ms | 16.4k/s · p99 3.73ms | 9.2k/s · p99 3.47ms |

### Real executor (in memory, 8 lane threads, 4 CPUs, heavy load)

| workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|
| point reads, zipf | 175.9k/s · p99 354.4µs | 194.9k/s · p99 293.3µs | 106.5k/s · p99 524.9µs | 63.3k/s · p99 842.4µs | 29.2k/s · p99 1.96ms |
| column scans | 177/s · p99 119.46ms | 1.7k/s · p99 13.38ms | 1.7k/s · p99 12.62ms | 1.6k/s · p99 15.06ms | 1.3k/s · p99 30.50ms |
| mixed 1% scans | 15.5k/s · p99 8.17ms | 87.6k/s · p99 988.6µs | 63.5k/s · p99 1.10ms | 46.3k/s · p99 1.43ms | 21.3k/s · p99 2.17ms |

The real run oversubscribes 4 CPUs with 24 threads, so the extra messages of
a wide band cost more here than they would on a machine with a core per lane.

```mermaid
xychart-beta
    title "Light load: point-read p99 on NVMe lanes (µs)"
    x-axis ["k=1 (columnar)", "k=2", "k=4", "k=8 (diagonal)"]
    y-axis "p99 µs" 0 --> 1400
    bar [1290, 645, 325, 165]
```

```mermaid
xychart-beta
    title "Heavy load: point reads on cluster nodes (k ops/s)"
    x-axis ["k=1 (columnar)", "k=2", "k=4", "k=8 (diagonal)"]
    y-axis "k ops/s" 0 --> 60
    bar [57.6, 34.5, 19.0, 10.0]
```

## What the results say

1. **`k` is a clean dial between latency and throughput.** Scans are
   identical for every `k` (simulator), as the design predicts. Only point
   reads change:
   - **Light load:** a wider band reads a row in parallel. `k = 8` lowers
     point-read latency against `k = 1` by 2.6× in memory, 7.8× on NVMe and
     1.5× with 4 KB cells. Over a network with 8-byte cells nothing changes:
     the round trip dominates.
   - **Heavy load:** every extra lane is an extra request. On CPU cores and
     cluster nodes `k = 1` gives the most throughput (up to 5.8× more than
     `k = 8` on cluster nodes), and the real executor agrees.
2. **One regime where the diagonal wins at every load: seek-bound lanes.**
   *Update (Phase 0c): this holds only for drives that serve one read at a
   time. With realistic NVMe queue depth (16+) `k = 1` wins; see
   [phase0c-results.md](phase0c-results.md).*

   With NVMe-like lanes, `k = 8` beats `k = 1` on throughput (6.1k/s vs
   4.5k/s) *and* p99 (5.28 ms vs 34.70 ms) at heavy load, and on latency at
   light load, with identical scans. This is the first result where a
   diagonal layout beats the ClickHouse-style layout outright.
   **Caveat:** the simulator serves one request at a time per drive. A real
   NVMe drive serves many requests in parallel, which helps `k = 1`. This
   must be confirmed on real disks before it is claimed.
3. **The row store still owns point reads on drives.** A row in one place is
   one read; every layout in the column family pays one random read per
   column (68.6k/s vs at most 6.1k/s). The banded family is a better column
   store, not a replacement for a row store on point reads.

## Verdict

No single `k` beats the sharded column store everywhere, but the banded
diagonal is a **real, measurable dial**: wide bands for latency at light load
and on seek-bound storage, narrow bands for throughput under heavy load,
with column scans unchanged across the whole range. The sharded column store
is just one end of it (`k = 1`).

This turns the core idea into a concrete engine feature: **the database
chooses `k` itself**, per table or per segment, from the observed load and
the kind of storage underneath.

## Next steps

1. **Phase 0c: real storage lanes.** Lanes as files on disk with direct I/O
   and many requests in flight, to confirm or reject the NVMe result.
2. **Adaptive `k`.** A segment can be rewritten with a different `k` in the
   background (like compaction in an LSM tree). The engine watches load and
   latency targets and picks `k` per segment.
3. **Narrow scans across the band.** Queries that read a few columns of a
   row (`SELECT a, b WHERE id = ...`) could use the band to read just the
   lanes holding those columns. Not measured yet.

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- bands
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- bands-real --quick
```
