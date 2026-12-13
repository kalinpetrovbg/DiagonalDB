# Phase 0c: does the diagonal still win on real NVMe?

[Documentation](README.md) · [Earlier layout studies](README.md#earlier-layout-studies) · [Current engine](phase1-engine.md)

*Date: 2026-12-09 · Code: `DeviceModel` / `simulate_device` in `crates/diagonal-bench/src/sim.rs`, `qd` mode*

This study varies queue depth in a device model. The [local experiments](paired-experiments.md#lane-placement)
use a different workload and report timings for the paired engine.

## Question

Phase 0b found one regime where the pure diagonal beat the sharded column
store at every load: seek-bound lanes (NVMe model). That simulator served one
read at a time per drive. Real NVMe drives keep many reads in flight (queue
depth 32–64 and more), which helps a layout that sends 16 reads to one drive
(`k = 1`). Does the win survive?

Running on real disks on this laptop would not answer it: all "lanes" would
be files on the same SSD. So the simulator gained a more faithful drive
model instead:

- 5 µs per request on the drive's serial path (driver, controller);
- each random read occupies one of `queue depth` parallel flash slots for 80 µs;
- the bytes then cross one shared 2 GB/s bus per drive.

With queue depth 1 this model reproduces the Phase 0b NVMe numbers exactly,
which checks it. All 16 tests pass (7 bench, 9 core), including two new
tests for parallel reads and the shared bus.

## Results

8 drives, 1,048,576 rows × 16 columns. Light load = 1 client, heavy load = 32
clients. Throughput · p99 latency of point reads (of scans for the scan
rows). Column scans are the same for every `k` at every queue depth and are
left out below.

| queue depth | workload | row-partitioned | k=1 (columnar) | k=2 | k=4 | k=8 (diagonal) |
|---|---|---|---|---|---|---|
| 1 | points, light | 11.8k/s · 85.1µs | 778/s · 1.29ms | 1.6k/s · 645.0µs | 3.1k/s · 325.0µs | **6.1k/s · 165.0µs** |
| 1 | points, heavy | 68.4k/s · 2.30ms | 4.5k/s · 34.70ms | 5.4k/s · 19.35ms | 5.9k/s · 10.40ms | **6.1k/s · 5.28ms** |
| 1 | mixed 1%, heavy | 9.9k/s · 17.29ms | 4.5k/s · 34.02ms | 5.3k/s · 19.35ms | 5.7k/s · 10.68ms | **5.9k/s · 6.17ms** |
| 4 | points, light | 11.8k/s · 85.1µs | 3.1k/s · 325.0µs | 6.1k/s · 165.0µs | **11.8k/s · 85.0µs** | **11.8k/s · 85.0µs** |
| 4 | points, heavy | 68.4k/s · 2.30ms | 17.9k/s · 8.78ms | 21.0k/s · 4.95ms | **22.4k/s · 2.72ms** | 11.8k/s · 2.72ms |
| 4 | mixed 1%, heavy | 9.9k/s · 17.29ms | 16.3k/s · 9.10ms | 18.8k/s · 5.39ms | **19.8k/s · 3.43ms** | 11.1k/s · 3.77ms |
| 16 | points, light | 11.8k/s · 85.1µs | 11.8k/s · 85.1µs | 11.8k/s · 85.0µs | 11.8k/s · 85.0µs | 11.8k/s · 85.0µs |
| 16 | points, heavy | 68.4k/s · 2.30ms | **68.4k/s · 2.30ms** | 40.8k/s · 2.55ms | 22.4k/s · 2.72ms | 11.8k/s · 2.72ms |
| 16 | mixed 1%, heavy | 9.9k/s · 17.29ms | **48.4k/s · 3.08ms** | 32.8k/s · 3.16ms | 19.8k/s · 3.43ms | 11.1k/s · 3.77ms |
| 64 | (identical to queue depth 16) | | | | | |

```mermaid
xychart-beta
    title "Queue depth 1: point reads, heavy load (k ops/s)"
    x-axis ["k=1 (columnar)", "k=2", "k=4", "k=8 (diagonal)"]
    y-axis "k ops/s" 0 --> 8
    bar [4.5, 5.4, 5.9, 6.1]
```

```mermaid
xychart-beta
    title "Queue depth 4: point reads, heavy load (k ops/s)"
    x-axis ["k=1 (columnar)", "k=2", "k=4", "k=8 (diagonal)"]
    y-axis "k ops/s" 0 --> 25
    bar [17.9, 21.0, 22.4, 11.8]
```

```mermaid
xychart-beta
    title "Queue depth 16+: point reads, heavy load (k ops/s)"
    x-axis ["k=1 (columnar)", "k=2", "k=4", "k=8 (diagonal)"]
    y-axis "k ops/s" 0 --> 70
    bar [68.4, 40.8, 22.4, 11.8]
```

## What the results say

1. **The Phase 0b NVMe win does not survive realistic drives.** At queue
   depth 16 and above, which every modern NVMe drive supports, the sharded
   column store (`k = 1`) reads its 16 cells in parallel inside one drive.
   It then matches the row store on point reads (68.4k/s, p99 2.30 ms) and
   is the best layout overall on the mixed workload (48.4k/s vs 11.1k/s for
   the pure diagonal). **The claim in Phase 0b is withdrawn for modern NVMe.**
2. **The middle of the dial wins on low-parallelism lanes.** At queue depth 4,
   `k = 4` beats both ends: 22.4k/s and p99 2.72 ms for point reads, against
   17.9k/s and 8.78 ms for `k = 1` and 11.8k/s for `k = 8`. This is the first
   case where a banded layout beats both the column store and the pure
   diagonal.
3. **The pure diagonal wins where every lane is serial.** At queue depth 1
   it is the best of the column family on every workload.

The rule that comes out: **the best band width is about how much parallelism
each lane lacks.** Fan-out (`k`) supplies parallelism *across* lanes; it pays
off only when there is not enough *inside* a lane. When each lane is already
highly parallel, `k = 1` wins.

## What this means for DiagonalDB

- On a **single modern NVMe server**, a ClickHouse-style layout (`k = 1`) is
  the right choice, and DiagonalDB should use it there. The diagonal does not
  bring a speed advantage on that hardware.
- The diagonal family earns its place where lanes are **serial or
  parallelism-limited**:
  - hard drives and cheap SATA SSDs;
  - cloud volumes with per-volume IOPS caps;
  - shard-per-core engines, where one core serves each lane;
  - cluster nodes reached through one connection each.
- The other arguments for `k > 1` were not affected by this experiment:
  perfect balance under hot rows and columns, and cheap erasure coding per
  row for failover (section 5 of [diagonal-storage.md](diagonal-storage.md)).
  These are now the strongest reasons to build the diagonal, not speed on
  NVMe.
- Adaptive `k` becomes more concrete: measure each lane's internal
  parallelism (queue depth that still improves throughput) and its load,
  then choose `k` per segment.

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- qd
```
