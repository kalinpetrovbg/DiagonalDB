# Diagonal storage: the idea behind DiagonalDB

*Author: Kalin Petrov · First written: 2026-12-09 · Status: research (Phases 0 to 0f done, Phase 1 next)*

## The principle

> **Store diagonally. Read by row or by column. Get the whole answer either way.**

![Store diagonally, read by row or by column](img/principle.svg)

The diagonal is how data is **stored**, never how it is **asked for**.
Users and agents see two plain calls:

| Call | Returns | Works like |
|---|---|---|
| `row(entity)` | everything about one entity: its table fields, JSON documents, graph edges, vector and history, assembled into one answer | a row store (PostgreSQL) |
| `column(key or shape)` | one field or one shape across all entities, every lane reading its part in parallel | a column store (ClickHouse) |
| `get(entity, key)` | the one cell where that row and that column cross | a key-value store |

Row stores are fast only for the first call; column stores only for the
second. That is why companies keep their data twice, in an OLTP and an
OLAP database, plus a document store, a graph database and a vector index,
joined by pipelines. The diagonal is the layout that serves **both
directions from one copy**, evenly, because every row and every column
crosses every lane.

The five shapes of an entity rotate down the diagonal: entity `r` keeps
shape `s` on lane `(r + s) mod 5`, so the table part of every entity lies on
the main diagonal, its JSON one lane to the right, its graph two. Two
consequences:

- **Combining shapes is arithmetic.** The JSON of an entity is always at a
  fixed offset from its table row, so a cross-model join is an address
  computation, not a key lookup in another system.
- **No shape owns a lane.** A burst of graph traversals or of document
  reads is spread over every lane, instead of overloading the one system
  that holds that shape today.

The idea came from two sketches by the author: the shapes `S`, `JSON`,
`GR`, `K-V` written in rows, each row shifted one step, so the structured
part falls on the diagonal. See [matrix-model.md](matrix-model.md#the-model-rotation).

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

![Which lane each cell goes to in four layouts](img/layouts.svg)

*Each colour is a lane. In a row store a whole row is one colour (one lane);
in a column-per-lane store a whole column is one colour. In the diagonal,
every row and every column contains every colour, so reading either one
uses all lanes. The banded diagonal (`k = 2`) is in between: each row uses 2
lanes, each column still uses all 4.*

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

```mermaid
flowchart LR
    K1["k = 1<br/>sharded column store<br/>row on 1 lane"] --> K2["k = 2"] --> K4["k = 4<br/>banded diagonal"] --> KN["k = N<br/>pure diagonal<br/>row on all lanes"]
    K1 -.- A1["most throughput under heavy load<br/>best on very parallel lanes (NVMe)"]
    KN -.- AN["lowest latency at light load<br/>perfect balance, failure-transparent reads"]
```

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
- on lanes that serve one read at a time the pure diagonal beat the sharded
  column store at every load.

**Phase 0c checked that against realistic drives**
([phase0c-results.md](phase0c-results.md)). Modern NVMe drives serve 16+
reads at once, and then `k = 1` wins: the drive already reads a row's cells
in parallel. At queue depth 4, `k = 4` beat both ends. The rule: **fan-out
pays off only when a lane lacks parallelism of its own** (hard drives,
IOPS-capped cloud volumes, shard-per-core engines, one connection per node).

No fixed `k` wins everywhere, so the engine should **choose `k` itself**, per
table or per segment, from the observed load and how parallel each lane is.

## 5. Failover: what happens when a lane dies

*Design, simulated in Phases 0d and 0e ([phase0d-results.md](phase0d-results.md), [phase0e-results.md](phase0e-results.md)): storage, degraded reads and balance confirmed; faster rebuild rejected; column parity added for scans.*

### The problem is different from a row store

In a sharded row store, losing a node loses **some rows completely** and
leaves the others intact. In the diagonal layout every row is spread over
`k` lanes, so losing one lane damages **every row a little** (and `1/N` of
every column). Without redundancy the whole table would be degraded, so
redundancy is mandatory, not optional.

### The answer: erasure coding along the band

Because a row is already spread over `k` lanes, it can carry its own parity,
like RAID inside every row:

```text
row r:   [data on k lanes] + [parity on p more lanes]      k + p <= N
```

- Each row band gets `p` parity cells (Reed-Solomon), placed on `p` further
  lanes by the same diagonal arithmetic.
- **Any `p` lanes can fail** and every row is still readable: read the
  surviving lanes and decode the missing cells.
- **Cost:** `p / k` extra storage. For `k = 4, p = 2` that is 50% and
  survives two failures. Three-way replication costs 200% for the same
  guarantee.

This turns the weakness from Phase 0 into a strength. A diagonal row read
already fans out to `k` lanes, so a **degraded read costs almost nothing
extra**: it asks the surviving lanes it was going to ask anyway and decodes
on the client. A row store that wants erasure coding has to stripe *across*
rows, and then a single point read in degraded mode suddenly fans out to many
nodes.

Column scans can also be protected along the other direction: a parity
segment per column across lanes, so one lane's part of a column is rebuilt
from the other lanes' segments without touching other columns. Two parity
directions together (row parity plus diagonal parity) is a known, proven
idea in storage: the RAID-DP and EVENODD codes used in disk arrays.

### Failover sequence

```mermaid
sequenceDiagram
    participant L as Lane 3 (fails)
    participant M as Metadata service (Raft)
    participant C as Clients and planner
    participant S as Surviving lanes
    L--xM: heartbeats stop
    M->>M: new epoch: lane 3 down
    M-->>C: lane map, epoch 42
    C->>S: reads skip lane 3, ask k other lanes instead
    S-->>C: data + parity shards
    C->>C: decode missing cells (µs)
    Note over C,S: degraded mode: no data moved, no promotion
    M->>S: rebuild lane 3 onto a replacement
    S-->>M: rebuilt
    M-->>C: epoch 43: lane 3 up
```

1. **Detection.** Lanes send heartbeats to a small metadata service (a Raft
   group of 3–5 nodes, like etcd). It owns the **lane map**: which lane is
   where, with an epoch number that grows on every change.
2. **Degraded mode, immediately.** When a lane misses its heartbeats, the
   metadata service publishes a new epoch marking it *down*. Clients and
   query planners stop sending requests to it and decode the missing cells
   from parity. No data moves and nothing is promoted, so there is no
   failover pause beyond detection time.
3. **Balanced degradation.** Decoding reads are spread over *all* surviving
   lanes, because every row and column is. In a replicated row store, all
   of the dead node's traffic lands on its one replica, which then runs at
   double load. The diagonal has no such hotspot after a failure either.
4. **Rebuild.** A replacement lane is rebuilt by decoding from the surviving
   lanes of each band. *Measured in Phase 0d:* decoding reads `k` times more
   data than copying from a replica, so rebuild is **not** faster than with
   copies: equal onto a dedicated new lane (its write speed is the limit),
   2.5–3.5× slower when spread over all survivors.
5. **Back to normal.** When the rebuild finishes, a new epoch marks the lane
   *up* and reads stop decoding.

### Writes and recent data

Parity makes a row write touch `k + p` lanes, which must change together. The
engine therefore splits data into two tiers, as LSM trees do:

- **Hot tier:** new writes go to a write-ahead log and a memtable that are
  **replicated with Raft** (3 copies). Failover here is a Raft leader
  election, which takes a few hundred milliseconds.
- **Sealed tier:** when the memtable fills, it is written as diagonal tiles
  with parity in one batch, so the parity is computed once per tile instead
  of once per write. Sealed tiles never change in place.

```mermaid
flowchart LR
    W["Write from an agent"] --> WAL["WAL<br/>Raft, 3 copies<br/>commit = acknowledged"]
    WAL --> MT["Memtable<br/>readable at once"]
    MT -->|"full"| SEAL["Seal: build diagonal tiles<br/>data + column parity, one batch"]
    SEAL --> TILES[("Sealed tiles<br/>on all lanes<br/>never changed in place")]
    SEAL -->|"tiles durable"| TRUNC["Truncate WAL"]
    TILES --> COMP["Compaction<br/>merge tiles, drop old versions,<br/>rewrite parity"]
    COMP --> TILES
```

*Phase 0f ([phase0f-results.md](phase0f-results.md)):* because parity is
computed once per sealed tile, write latency is one Raft commit for every
scheme. Half-size sealed data lets column parity sustain 33% more ingest
than 3 copies, and 68% more once compaction rewrites tiles three times.

### What this adds to the choice of `k`

With `k = 1` (the sharded column store) a row lives on one lane, so the only
protection is full replication. Wider bands make erasure coding per row
possible and cheaper: `p / k` overhead. Failover is a third reason, besides
latency and balance, to pick `k > 1`.

### Measured in Phase 0d

Against three copies of a sharded column store, both surviving any two
failures, on 8 cluster nodes:

- parity k=4, p=2 uses **1.5× storage instead of 3×**;
- after one failure, copies lose 35% of point-read throughput and push the
  busiest lane to 2.11× the average; parity loses **17%** and stays at
  **1.30×**; point-read p99 with parity barely moves;
- **degraded column scans collapse with row parity** (4.7× slower against
  1.6× for copies): rebuilding one column's lost segment needs whole row
  shards. The fix is parity in the column direction too (Phase 0e);
- rebuild is not faster than with copies (see step 4).

### Measured in Phase 0e: parity in both directions

**Column parity** groups lanes in fours; each column's 4 segments in a group
get 2 parity segments in the next group, rotated by column. A lost segment
is rebuilt from 4 contiguous segments instead of whole row shards.

- Column parity (1.5×) brings degraded scans close to 3 copies: −48% with a
  lane down, against −38% for copies and −79% for row parity.
- Row + column parity (2.0×) is the best on degradation: point reads −17%,
  mixed workload −25% (copies: −37%), scans −48%.
- **The pure diagonal with column parity has failure-transparent point
  reads:** with one or two lanes down its point-read throughput and p99 do
  not change, because every read already touches every lane and the extra
  helper reads spread evenly. Three copies lose 35–40%.

Protection then becomes a per-table choice: column parity (1.5×) by default,
row + column parity (2.0×) for point-heavy tables, pure diagonal with column
parity where a failure must not be visible.

## 6. Why this is "AI agent-first"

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
5. **One model for every shape of data.** Tables, JSON documents, graph
   edges, embeddings and time series are all cells `(entity, key) → value`
   of one sparse matrix, placed by the same diagonal rule. See
   [matrix-model.md](matrix-model.md): the **Entity Matrix**. Its first test
   (Phase 0g) shows the diagonal is the best in-memory layout for power-law
   graphs, where popular vertices are hot rows and hot columns at once.

## 7. Roadmap

| Phase | Goal | Success criterion |
|---|---|---|
| 0 ✅ | Prototype and measure the pure diagonal | Done: scans and balance confirmed, fan-out identified as the cost |
| 0b ✅ | Banded diagonal with tunable `k` | Done: `k` trades light-load latency against heavy-load throughput; diagonal wins on seek-bound lanes (simulated) |
| 0c ✅ | Drives with internal parallelism (queue depth) | Done: the NVMe win does not hold at queue depth 16+; `k = 4` wins at depth 4; fan-out helps only parallelism-limited lanes |
| 0d ✅ | Failover: parity per row band, degraded reads, rebuild | Done: half the storage, gentler degradation and balance confirmed; degraded scans collapse; rebuild slower |
| 0e ✅ | Row + column parity | Done: column parity fixes degraded scans at 1.5×; row+column 2.0× degrades less than 3 copies; pure diagonal + column parity has failure-transparent point reads |
| 0f ✅ | Writes: write-ahead log, memtable, sealing tiles with parity | Done (analytic): same latency for all schemes; column parity ingests 33–68% more than 3 copies |
| 0g ✅ | Graphs as an entity × entity matrix ([matrix-model.md](matrix-model.md)) | Done: in memory the diagonal gives 2.6× the throughput of by-source storage on popular vertices and the most even storage; the 2D grid wins across a cluster |
| 1a ✅ | Storage engine for the Entity Matrix ([phase1-engine.md](phase1-engine.md)): fields, documents and edges in one store; WAL, tiles, compaction, recovery | Done: 500k cells/s ingest, 6 bytes per cell on disk, ~10 µs whole-entity reads; the diagonal's row reads are 22% behind by-row in one process |
| 1b ✅ | Five shapes (table, JSON, graph, vector, history), the shape rotation as a placement, `row` / `column` / `shape` / `nearest` API, MCP server ([phase1b-shapes.md](phase1b-shapes.md)) | Done: an agent uses the store as its memory over MCP; the shape rotation reads a row from 5 lanes and is 6% behind by-row, against 21% for the pure diagonal |
| 1c ✅ | The same agent-memory workload on PostgreSQL 17 + JSONB + pgvector ([phase1c-postgres.md](phase1c-postgres.md)) | Done: the stop criterion is met. Analytics 16–21× faster, whole entity 1.7× and one field 14× faster than Postgres server side, load 3.4× faster, 9.6× less disk, no schema; hot entities wait for 1d |
| 1d ✅ | One executor per lane, concurrent writers, hot-entity workload against Postgres ([phase1d-concurrency.md](phase1d-concurrency.md)) | Done: the fourth criterion is met. No skew penalty, against about 5× for Postgres; 1.1–1.3M writes/s on one hot entity; column scans 2.6–3.8× faster; readers of a hot entity slow its writers more than in Postgres |
| 1e ✅ | Versioned cells (MVCC), direct JSON output, seals without stopping writers ([phase1e-mvcc.md](phase1e-mvcc.md)) | Done: readers on a hot entity cost writers about 30% (87% in 1d), as in Postgres; 19× Postgres's writes and 3.3× its reads in that mix; whole entity 46k/s, 9.7× Postgres (2.9× server side). None of the gains depends on the diagonal |
| 1f ✅ | The diagonal question: independent lanes of fixed capacity, skewed popularity, seven placements at a fixed row-read p99 ([phase1f-placement.md](phase1f-placement.md)) | Kill criterion met only for shard-per-core lanes: 2.03× by row, but hashing by cell gets 96% of it. In a cluster the diagonal is at 0.53× and banded k=4 at 1.00×. Placement stays a per-store choice |
| 1g | Shard-per-core lanes in the engine: each lane owned by a pinned thread; the primary workload by row, banded, hashed and diagonal | The diagonal must reach 1.5× by row in the real engine, or it is recommended for no deployment |
| 1c | Same agent-memory workload on PostgreSQL | Clearly better on at least two of: speed, hot entities, analytics, simplicity of cross-model queries |
| 1 | On-disk format for the Entity Matrix: tiles, lanes, dense and sparse column segments, row index, compression | Persisted data survives restart, compression ratio close to columnar |
| 2 | Engine: write-ahead log, memtable flushed into diagonal tiles, parallel reads | Sustained writes plus reads in one process |
| 3 | SQL subset (`SELECT`, `WHERE`, `GROUP BY`) with a lane-aware planner | Run standard benchmarks (TPC-H subset, YCSB, CH-benCHmark) |
| 4 | Agent layer: MCP server, vector columns, change history | An AI agent uses DiagonalDB as its memory |
| 5 | Distributed mode: lane = cluster node; adaptive `k` | Beats a sharded ClickHouse + PostgreSQL pair on HTAP workloads |

## 8. Open questions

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
