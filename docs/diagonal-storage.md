# Diagonal storage and lane placement

[Documentation](README.md) · [Paired matrix](paired-matrix.md) · [Storage engine](phase1-engine.md)

## 1. Two uses of the diagonal

[Paired matrices](paired-matrix.md) use the main diagonal to store a count for
each name. Placement answers a separate question. Given the numeric IDs of a
row and a column, which lane holds this cell?

The experiments below use dense, synthetic tables. The [storage engine](phase1-engine.md)
uses sparse tiles and versioned updates. Its default placement uses the same
lane formula. The [agent book](paired-matrix.md#how-agents-use-the-diagonal)
uses the logical diagonal for counts of open contracts and affected peers.
Those queries have the same meaning across physical placements.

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

Every run of `N` consecutive columns in a fixed row visits every lane once.
The same is true of consecutive rows in a column. Cells at `(a, b)` and
`(b, a)` have the same sum and live on the same lane. This property matters
for two independent statements about the same pair.

In a dense table, each lane stores cells in column order. When the row
count is divisible by `N`, integer division gives the local offset.

```text
offset(r, c) = c * (rows / N) + r / N
```

The sparse store uses the formula for the lane and looks up the cell inside
that lane. Missing cells allocate no slots in a dense grid.

![Four dense table layouts, with one colour per lane](img/layouts.svg)

A hot cell can still overload one lane. Sparse rows can miss lanes entirely.
With even `N`, the main diagonal itself uses only half of the lanes because
its lane number is `2r mod N`.

## 3. What Phase 0 measured

The [dense layout experiments](phase0-results.md) compared row, sharded
columnar, column-per-lane and diagonal placement. With simulated NVMe-like
lanes under one mixed workload the diagonal reached 6.2 ms p99, against
17–34 ms for the other layouts. Reading a single row could be 4–7× slower
because a read has to contact every lane.

## 4. The banded diagonal

Make the fan-out a parameter `k`: the number of lanes one row spans
(`k` divides `N`):

```
lane(r, c) = (r + (c mod k) * (N / k)) mod N
```

| `k` | What it becomes |
|---|---|
| `1` | sharded column store (a row lives on one lane) |
| `N` | pure diagonal (a row spans every lane) |
| `1 < k < N` | banded diagonal |

```mermaid
flowchart LR
    K1["k = 1<br/>sharded column store<br/>row on 1 lane"] --> K2["k = 2"] --> K4["k = 4<br/>banded diagonal"] --> KN["k = N<br/>pure diagonal<br/>row on all lanes"]
    K1 -.- A1["most throughput under heavy load<br/>best on very parallel lanes (NVMe)"]
    KN -.- AN["lowest latency at light load<br/>perfect balance, failure-transparent reads"]
```

A row can be read from `k` lanes. A dense column still spans all lanes.
The [bandwidth experiment](phase0b-results.md) found that larger bands
helped at low load when the cost of a lane request was small. The
[queue depth experiment](phase0c-results.md) found that lanes serving
many requests at once often worked best with `k = 1`. In the persistent
engine placement is selected when the directory is created.

## 5. Failover: what happens when a lane dies

> **Simulation scope.** The [row parity](phase0d-results.md) and
> [column parity](phase0e-results.md) studies compare hypothetical
> multi-node designs. The running engine has a local write-ahead log.
> Replication, failover and reconstruction across nodes remain on the
> [distributed storage roadmap](../ROADMAP.md#phase-4-distributed-storage).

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

Parity makes a row write touch `k + p` lanes, which must change together.
The [write cost model](phase0f-results.md) assumes two tiers.

- The model assumes a hot tier with a three-copy replicated log and
  an in-memory table. Its failover scenario assumes a leader election.
- In the sealed tier, a full in-memory table is written as diagonal tiles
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

## Further experiments

- [Power-law row and column access](phase0g-results.md)
- [Calibrated placement simulator](phase1f-placement.md)
- [Transactional reconciliation and benchmarks](paired-matrix.md)
