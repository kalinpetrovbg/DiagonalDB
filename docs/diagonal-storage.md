# Diagonal storage: the idea behind DiagonalDB

*Author: Kalin Petrov · First written: 2026-12-09 · Status: research (Phases 0 and 0b done, Phase 0c next)*

## 1. The question

Every database decides where each cell of a table physically lives.

- **Row stores** (PostgreSQL, MySQL) keep a **row** together. Reading one
  record is fast; scanning one column means reading every column.
- **Column stores** (ClickHouse) keep a **column** together. Scanning and
  aggregating is fast; reading one record means collecting it from many
  places.

Both are one-dimensional choices: horizontal or vertical. DiagonalDB asks
what happens if data is laid out along the **third direction of a table:
the diagonal**.

## 2. The diagonal layout

A table is spread over `N` independent **lanes**. A lane is anything that
works in parallel: a CPU core, a disk, a cluster node, a GPU thread block.

Cell `(row r, column c)` lives on lane:

```
lane(r, c) = (r + c) mod N
```

```text
          c0  c1  c2  c3
   r0 →   L0  L1  L2  L3
   r1 →   L1  L2  L3  L0        lane L0 = { r0.c0, r1.c3, r2.c2, r3.c1 }
   r2 →   L2  L3  L0  L1        one wrapped diagonal of the table
   r3 →   L3  L0  L1  L2
```

Each lane holds one diagonal, so it holds cells of **every row and every
column**. Inside a lane the cells are grouped by column, so a column scan is
still one contiguous, compressible read, as in a column store:

```
offset(r, c) = c * (rows / N) + r / N
```

No index is needed: the address of every cell is pure arithmetic.

### Properties

| | Row store | Column store | Diagonal |
|---|---|---|---|
| Read a whole row | one lane | one lane (sharded) or all lanes | all lanes in parallel |
| Scan one column | all lanes, reading every column | contiguous on one or all lanes | contiguous on all lanes |
| Hot row (one entity queried a lot) | one lane overloaded | one lane overloaded | spread over all lanes |
| Hot column (one metric queried a lot) | fine | one lane overloaded (column-per-lane) | spread over all lanes |
| Compression | weak (mixed types) | strong | strong (column segments in each lane) |

**Defining property:** every row and every column is spread evenly over
every lane, so no access pattern can create a hotspot.

## 3. What Phase 0 proved

The prototype (`crates/diagonal-core`, `crates/diagonal-bench`) compared the
diagonal with row, sharded-columnar (ClickHouse-style) and
column-per-lane layouts. Full results: [phase0-results.md](phase0-results.md).

- ✅ Column scans as fast as the best column store.
- ✅ Perfect lane balance (1.00×) under every workload, the only layout to
  achieve it.
- ✅ Best tail latency for mixed workloads where reads are expensive
  (NVMe-like lanes): p99 6.2 ms versus 17–34 ms.
- ❌ Reading one row is 4–7× slower, because it fans out to every lane and
  pays the per-request cost on each.

The pure diagonal is not better than ClickHouse-style sharding in general.
Its weakness is one measurable cost: **fan-out width**.

## 4. The banded diagonal (the core idea going forward)

Make the fan-out a parameter `k`: the number of lanes one row spans
(`k` divides `N`):

```
lane(r, c) = (r + (c mod k) * (N / k)) mod N
```

| `k` | What it becomes |
|---|---|
| `1` | sharded column store (a row lives on one lane) |
| `N` | pure diagonal (a row spans every lane) |
| `1 < k < N` | **banded diagonal**: a new family between the two |

With a band of width `k`:

- a row read touches only `k` lanes (fan-out cost under control);
- a hot row is split over `k` lanes instead of hitting one;
- a column scan still uses **all** lanes, contiguously;
- wide rows (embeddings, documents) are read with `k` lanes of bandwidth.

Rows, columns and diagonals stop being different databases and become
**points on one dial**. One storage engine covers OLTP, OLAP and everything
in between.

**Phase 0b measured the dial** ([phase0b-results.md](phase0b-results.md)):

- column scans are identical for every `k`;
- at light load a wider band reads a row faster: 2.6× in memory, 7.8× on
  NVMe-like lanes, 1.5× with 4 KB cells;
- at heavy load a narrower band gives more throughput, because each extra
  lane is an extra request;
- on seek-bound lanes (NVMe model) the pure diagonal beat the sharded column
  store at every load, on throughput and p99. This still has to be confirmed
  on real disks.

No fixed `k` wins everywhere, so the engine should **choose `k` itself**, per
table or per segment, from the observed load and the storage underneath.

## 5. Why this is "AI agent-first"

1. **Agents create mixed workloads.** An agent asks "everything about
   entity X" (a row) and "how many X happened this week" (a column
   aggregate) in the same session. Today that needs two databases (OLTP +
   OLAP) and a pipeline between them. A banded diagonal serves both from one
   copy of the data.
2. **Agents create hotspots.** Many agents working on the same task hammer
   the same entities. The diagonal family spreads hot rows and hot columns
   over lanes by construction.
3. **The layout tunes itself.** `k` can be chosen per table, per segment or
   per time window by watching the workload. The database adapts its own
   physical shape, a decision made by the engine, possibly with an AI
   model, rather than by a DBA.
4. **Machine-first interface.** Later phases expose the engine to agents
   directly (MCP server, JSON API, vector columns, history of every change),
   without human-centric abstractions in the way.

## 6. Roadmap

| Phase | Goal | Success criterion |
|---|---|---|
| 0 ✅ | Prototype and measure the pure diagonal | Done: scans and balance confirmed, fan-out identified as the cost |
| 0b ✅ | Banded diagonal with tunable `k` | Done: `k` trades light-load latency against heavy-load throughput; diagonal wins on seek-bound lanes (simulated) |
| 0c | Real storage lanes (files, direct I/O, many reads in flight) | Confirm or reject the seek-bound win on real disks |
| 1 | On-disk format: tiles, lanes, column segments, compression | Persisted data survives restart, compression ratio close to columnar |
| 2 | Engine: write-ahead log, memtable flushed into diagonal tiles, parallel reads | Sustained writes plus reads in one process |
| 3 | SQL subset (`SELECT`, `WHERE`, `GROUP BY`) with a lane-aware planner | Run standard benchmarks (TPC-H subset, YCSB, CH-benCHmark) |
| 4 | Agent layer: MCP server, vector columns, change history | An AI agent uses DiagonalDB as its memory |
| 5 | Distributed mode: lane = cluster node; adaptive `k` | Beats a sharded ClickHouse + PostgreSQL pair on HTAP workloads |

## 7. Open questions

- Which band formula is best: the one above, or a rotation per tile, or a
  hash-based variant?
- How should `k` be chosen automatically, and can it change per segment
  without rewriting the whole table?
- How do updates and deletes work when one row is spread over `k` lanes:
  per-lane write-ahead logs, or one transaction across lanes?
- Does the diagonal layout bring anything to GPUs, where lanes are thousands
  of threads and memory-bank conflicts are a known problem?
- What prior art exists? Skewed storage in parallel memory systems (1970s)
  uses the same arithmetic for array access; no database engine built on it
  is known so far.
