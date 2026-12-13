# Phase 0f: the write path

[Documentation](README.md) · [Earlier layout studies](README.md#earlier-layout-studies) · [Current engine](phase1-engine.md)

*Date: 2026-12-09 · Code: `crates/diagonal-bench/src/writes.rs`, `writes` mode · Method: analytic model*

## Design assumptions

This early cost model assumes a replicated log. The current [local
engine](phase1-engine.md#files-and-recovery) measures synchronization
on one machine. The [roadmap](../ROADMAP.md#phase-4-distributed-storage)
puts replication after the agent workload and pilot decisions.

Parity cannot be updated cell by cell cheaply: changing one cell would mean
reading and rewriting the parity of its row band and its column stripe on
other lanes. The model assumes that sealed data stays immutable.

1. **Write-ahead log (hot tier).** Every write is appended to a WAL that is
   replicated with Raft, 3 full copies, committed when a majority has it.
   The model assumes acknowledgement after a majority commit and
   continued access to that majority after one node fails.
2. **Memtable.** Committed writes are also applied to an in-memory table,
   so they are readable at once.
3. **Sealing.** When the memtable fills, it is written once as a set of
   diagonal tiles, data and parity together, computed in one batch: no
   read-modify-write. After the tiles are durable, the WAL is truncated.
4. **Compaction.** Updates and deletes are new versions in later tiles.
   Background compaction merges tiles and drops dead versions; every rewrite
   also rewrites the parity.

So **write latency is the Raft commit, identical for every redundancy
scheme**. Schemes differ only in how many bytes the cluster must write and
send per user byte, which caps sustained ingest.

## Model

Per user byte:

- disk bytes = `3 (WAL) + storage × (1 + compaction rewrites)`
- network bytes = `2 (WAL followers) + storage × (1 + rewrites) × 7/8`
  (sealed tiles spread over 8 lanes, so 7/8 of them leave the writing node)

8 lanes, 1 GB/s disk and 1.25 GB/s network per lane. Ingest = the lower of
total disk bandwidth ÷ disk bytes and total network bandwidth ÷ network bytes.

## Results

Each cell: disk bytes · network bytes per user byte · sustained ingest
(bottleneck).

| scheme | storage | sealed once | + 1 compaction rewrite | + 3 compaction rewrites |
|---|---|---|---|---|
| 3 copies, k=1 | 3.00× | 6.00 · 4.62 · 1.33 GB/s (disk) | 9.00 · 7.25 · 0.89 GB/s (disk) | 15.00 · 12.50 · 0.53 GB/s (disk) |
| column parity (4+2) | 1.50× | 4.50 · 3.31 · **1.78 GB/s** (disk) | 6.00 · 4.62 · **1.33 GB/s** (disk) | 9.00 · 7.25 · **0.89 GB/s** (disk) |
| row + column parity | 2.00× | 5.00 · 3.75 · 1.60 GB/s (disk) | 7.00 · 5.50 · 1.14 GB/s (disk) | 11.00 · 9.00 · 0.73 GB/s (disk) |

```mermaid
xychart-beta
    title "Sustained ingest with 3 compaction rewrites (GB/s)"
    x-axis ["3 copies", "column parity", "row+column parity"]
    y-axis "GB/s" 0 --> 1
    bar [0.53, 0.89, 0.73]
```

## What the results say

1. **Parity ingests more.** Column parity sustains 33% more ingest than 3
   copies when data is sealed once (1.78 against 1.33 GB/s), because the
   sealed data is half the size. Row + column parity: +20%.
2. **The advantage grows with compaction.** Every compaction rewrite
   multiplies the redundancy. With 3 rewrites (typical for an LSM tree),
   column parity ingests 68% more than 3 copies (0.89 against 0.53 GB/s).
3. **The WAL becomes the dominant cost** for parity schemes sealed once: 3 of
   4.5 disk bytes are WAL. Two ways to cut it, to evaluate later:
   - keep the WAL on fast, small devices and truncate it as soon as tiles
     are sealed;
   - make compaction rarer by sizing tiles to match how agents write (mostly
     appends, few updates).
4. **The model fixes write latency and durability.** All schemes use
   the same assumed replicated log. The calculation does not measure
   how long a real commit or leader election takes.

This is an analytic model, not a measurement. It ignores CPU for encoding
(Reed-Solomon encoders run at several GB/s per core, well above these
ingest rates) and assumes compaction rewrites whole tiles.

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- writes
```
