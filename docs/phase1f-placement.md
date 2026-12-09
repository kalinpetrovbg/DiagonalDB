# Phase 1f: does the diagonal earn its place?

*Date: 2026-12-09 · Code: [`crates/diagonal-bench/src/placement.rs`](../crates/diagonal-bench/src/placement.rs)*

## Why this phase

Phases 1c–1e put DiagonalDB well ahead of PostgreSQL on an agent-memory
workload. None of those gains comes from the diagonal placement:
- the PostgreSQL comparisons ran on `shapes w=1`;
- on one 4-CPU machine, the diagonal has the slowest row reads and no
  faster scans;
- the placements end within 8% of each other on writes and on mixed reads
  and writes.

The case for DiagonalDB mixes three claims:
1. **One model** for every shape of data: cells of one matrix.
2. **Column reads** as a first-class access path.
3. **The diagonal placement** of cells over lanes.

The first does not imply the others. This phase tests the third claim
alone, under the conditions where it should help most.

## The hypothesis

Only one property belongs to the diagonal alone: a popular entity *and* a
popular column are both spread over all lanes.
- Placing by row puts a hot entity on one lane.
- Placing by column puts a hot column on one lane.

That can only matter when two things hold:
- **lanes are independent resources with a fixed capacity** (cores pinned
  to shards, disks, machines);
- **access is skewed.**

The price is fan-out. A row read touches every lane: it pays a request on
each, and its latency follows the slowest one.

So the test pits the diagonal's even load against its fan-out cost.

## Pre-registered design

This section was committed before any result was produced. Nothing in it
changes after the runs.

### Lanes

Each lane is an independent server with a FIFO queue and a fixed
capacity, simulated event by event. Operations arrive open-loop as a
Poisson process, so slow lanes cannot hide their queues by slowing down
arrivals. An operation is split into one request per lane it touches. It
completes when its last request completes, plus the network latency `L`
of the regime.

**Request cost on a lane:**
- read: `o + b · cells`, where `cells` are the cells of the operation on
  that lane;
- write: `o + w`;
- column scan: `o + b_scan · cells`.

`o` is the per-request overhead on the lane.

**Two regimes:**

| Regime | Models | `o` | `L` | Row-read p99 target (SLO) |
|---|---|---|---|---|
| A, shard per core | lanes pinned to cores in one process | measured in the engine | 0 | 100 µs |
| B, cluster | lanes on separate machines | 10 µs (RPC handling on the server) | 50 µs | 1 ms |

`b`, `b_scan` and `w` are measured in the engine (`diagonal-store`) at the
start of the run. Where a measurement could be cut either way, the cut
favours the diagonal:
- `b` is the whole per-cell cost of a row read, coordinator work included.
  A larger per-cell cost makes the fan-out overhead relatively smaller.
- `w` is the whole cost of a commit. Heavier writes give more weight to
  write skew, which the diagonal spreads.

### Data

The Phase 1c data set: 100,000 customers in all five shapes, about 30
cells each, and power-law `bought` edges to products. Every write goes to
one of 16 extra fields `profile.live.f0 … f15`.

Cells are placed by the engine's own `Placement::lane`, with entity and
key ids given out in the order the engine's catalog gives them.

**Popularity:**
- customers are ranked by a seeded random permutation, then drawn by Zipf
  rank;
- results are the median over 5 seeds of that permutation, because
  placing by row depends on which hot entities happen to share a lane.

### Placements

| Placement | Cell `(r, c)` on lane | A row spans | A column spans |
|---|---|---|---|
| by row | `r mod N` | 1 lane | N lanes |
| by column | `c mod N` | up to N lanes | 1 lane |
| shapes w=1 | `r + shape` | 5 lanes | N lanes |
| banded k=4 | `r + (c mod 4) · N/4` | 4 lanes | N lanes |
| 2D grid | `(r mod √N) · √N + c mod √N` | √N lanes | √N lanes |
| hashed by cell | `hash(r, c) mod N` | N lanes | N lanes |
| diagonal | `(r + c) mod N` | N lanes | N lanes |

### Workloads

| Name | Operations |
|---|---|
| **Primary: agent memory** | 50% whole-entity reads, 50% single-field writes; entities Zipf s = 1.0; field uniform over the 16 live fields; N = 16 |
| Analytics added | the primary mix, with 0.1% of operations replaced by column scans: an aggregate over one of 11 columns (`balance`, `plan`, `active`, 7 usage days, `embedding`) or the buyers of a product (Zipf over products) |
| Skew | the primary mix with s = 0, 0.8, 1.2 |
| Lanes | the primary mix with N = 64 |
| Overhead | the primary mix in regime A with `o` from 0.1 µs to 30 µs |
| Graph | a power-law graph as in Phase 0g (65,536 vertices, 1M edges, s = 1.0): 50% out-neighbour reads, 50% in-neighbour reads, by popularity; by source instead of by row, by destination, the 2D grid and edges hashed by `(u, v)` |

### Metric

The highest arrival rate at which the p99 of whole-entity reads stays
within the SLO, found by bisection. Each evaluation simulates
400,000 operations, after a warm-up of 50,000.

For the graph workload, the p99 of all reads counts.

### Kill criterion

**The diagonal stays the basis of the design only if,** on the primary
workload, its highest rate within the SLO is at least **1.5× that of
placement by row**, in regime A or regime B.

**Otherwise:**
- the diagonal stops being presented as the basis of DiagonalDB;
- it remains one placement option, next to the others;
- the project stands on the cell model.

**Reading the outcome:**
- If banded k=4 or shapes passes where the pure diagonal does not, the
  gain comes from a small fan-out, not from the diagonal.
- A win confined to a secondary workload (for example the graph) marks a
  niche for the diagonal, not a basis.
- If hashing by cell does as well as the diagonal, the gain comes from
  spreading cells, not from the diagonal's structure. The diagonal is then
  one regular way to spread them, and must show what it adds over a hash.
- If the 2D grid does as well, spreading a row over √N lanes is enough.

### Amendment, before any result

Two placements were added to the design: the 2D grid and hashing by cell
(by edge in the graph). The first run was stopped and its output
discarded unread. The kill criterion is unchanged.

## Results

Two full runs on 4 CPUs (`--cpus 4`), each with its own calibration. The
primary workload is the mean of the two runs. The other tables show the
second run, which is within 3% of the first except where noted.

### Calibration

| | Run 1 | Run 2 |
|---|---|---|
| whole-entity read, by row (1 lane) | 22.2 µs | 21.3 µs |
| whole-entity read, banded k=4 (4 lanes) | 23.8 µs | 25.3 µs |
| whole-entity read, diagonal (16 lanes) | 31.2 µs | 31.8 µs |
| `o`, fitted per lane request | 0.61 µs | 0.66 µs |
| `b`, fitted per cell (46.8 cells per customer) | 0.459 µs | 0.460 µs |
| `w`, one single-field commit | 4.01 µs | 4.12 µs |
| `b_scan`, per cell of a scan | 0.0117 µs | 0.0176 µs |

A request to a lane costs about 0.6 µs in the engine today. This is the
regime-A overhead.

### Primary workload: the kill criterion

Highest rate at which the p99 of whole-entity reads stays within the
target, with 16 lanes and Zipf 1.0. Each figure is the median of 5
popularity seeds, then the mean of 2 runs.

| Placement | Regime A, shard per core | ÷ by row | Regime B, cluster | ÷ by row |
|---|---|---|---|---|
| by row | 392k/s | 1.00× | 299k/s | 1.00× |
| by column | 712k/s | 1.82× | 155k/s | 0.52× |
| shapes w=1 | 539k/s | 1.37× | 251k/s | 0.84× |
| banded k=4 | 708k/s | 1.81× | 299k/s | 1.00× |
| 2D grid | 695k/s | 1.77× | 298k/s | 0.99× |
| hashed by cell | 763k/s | 1.94× | 160k/s | 0.53× |
| **diagonal** | **796k/s** | **2.03×** | **158k/s** | **0.53×** |

```mermaid
xychart-beta
    title "Regime A (shard per core): highest rate ÷ by row"
    x-axis ["by row", "by column", "shapes", "banded 4", "2D grid", "hashed", "diagonal"]
    y-axis "× by row" 0 --> 2.2
    bar [1.00, 1.82, 1.37, 1.81, 1.77, 1.94, 2.03]
```

```mermaid
xychart-beta
    title "Regime B (cluster): highest rate ÷ by row"
    x-axis ["by row", "by column", "shapes", "banded 4", "2D grid", "hashed", "diagonal"]
    y-axis "× by row" 0 --> 2.2
    bar [1.00, 0.52, 0.84, 1.00, 0.99, 0.53, 0.53]
```

In regime A the diagonal reaches 2.03× placement by row. **The kill
criterion is met.**

The diagonal's lowest seed beats hashing's highest seed in both runs
(806.7k vs 790.1k, and 783.4k vs 768.4k). Its seed range is also the
narrowest of all placements, under 1%. Placement by row ranges over 20%,
depending on which hot customers share a lane.

### What the pre-registered reading says

**The gain comes from spreading the hot entity, not from the diagonal's
structure.**
- Hashing by cell reaches 96% of the diagonal's rate.
- Banded k=4 and the 2D grid each spread a row over only 4 lanes, and still
  reach 87–89%.
- The diagonal adds about 4% over a hash, through its exact balance: an
  entity's consecutive columns land on distinct lanes, with no hash
  collisions.

**The gain holds only in regime A.**
- In a cluster (`o` = 10 µs, `L` = 50 µs), the diagonal reaches half the rate
  of placement by row.
- Banded k=4 and the 2D grid match placement by row there.

Every operation pays the lane overhead `o` on each lane it touches. The
diagonal touches 16 lanes, so it pays that cost 16 times over.

### Per-request overhead (regime A, primary workload)

| `o` | by row | by column | shapes w=1 | banded k=4 | 2D grid | hashed | diagonal |
|---|---|---|---|---|---|---|---|
| 0.1 µs | 1.00× | 2.23× | 1.44× | 1.91× | 1.87× | 2.41× | **2.58×** |
| 0.3 µs | 1.00× | 2.05× | 1.41× | 1.87× | 1.83× | 2.21× | **2.34×** |
| 1 µs | 1.00× | 1.63× | 1.34× | 1.75× | 1.72× | 1.73× | **1.78×** |
| 3 µs | 1.00× | 1.07× | 1.19× | **1.50×** | 1.48× | 1.13× | 1.13× |
| 10 µs | 1.00× | 0.59× | 0.95× | **1.14×** | 1.14× | 0.61× | 0.59× |
| 30 µs | 1.00× | 0.41× | 0.79× | **1.05×** | 1.04× | 0.42× | 0.41× |

The crossover lies between 1 and 3 µs per lane request:
- below it, the diagonal leads;
- above it, banded k=4 and the 2D grid lead;
- from 10 µs on, the diagonal falls well below placement by row.

A lock and a lookup in the same process cost less than 1 µs. A message
to another core costs about 1 µs. A network hop costs more than 3 µs.

### Skew

The ratio to placement by row, for each Zipf exponent `s` (16 lanes):

| Zipf s | Regime A: banded k=4 | Regime A: hashed | Regime A: diagonal | Regime B: banded k=4 | Regime B: diagonal |
|---|---|---|---|---|---|
| 0 (uniform) | **1.41×** | 1.22× | 1.21× | 0.62× | 0.24× |
| 0.8 | **1.42×** | 1.31× | 1.31× | 0.74× | 0.32× |
| 1.0 | 1.80× | 1.93× | **2.01×** | 1.00× | 0.53× |
| 1.2 | 2.54× | 3.26× | **3.63×** | **1.35×** | 0.91× |

The diagonal leads only from s = 1.0 upward.
- Under milder skew in regime A, banded k=4 and the 2D grid lead (2D grid
  1.38× and 1.39×).
- With uniform access in regime B, placement by row is best.

### 64 lanes

| Placement | Regime A | ÷ by row | Regime B | ÷ by row |
|---|---|---|---|---|
| by row | 597k/s | 1.00× | 455k/s | 1.00× |
| banded k=4 | 1.70M/s | 2.85× | **715k/s** | **1.57×** |
| 2D grid | **2.20M/s** | **3.69×** | 655k/s | 1.44× |
| hashed by cell | 1.90M/s | 3.18× | 277k/s | 0.61× |
| diagonal | 2.01M/s | 3.37× | 254k/s | 0.56× |

With 64 lanes, the 2D grid overtakes the diagonal in regime A: it spreads
a row over 8 lanes and pays 8 overheads instead of 64.

### Analytics added: 0.1% column scans

| Placement | Regime A, run 1 | Regime A, run 2 | Regime B |
|---|---|---|---|
| by row | 1.00× | 1.00× | 1.00× |
| by column | 0.05× | 0.04× | 0.07× |
| shapes w=1 | 1.35× | 1.19× | 0.84× |
| banded k=4 | 1.75× | **1.49×** | 1.00× |
| 2D grid | 0.24× | 0.18× | 0.96× |
| hashed by cell | 1.79× | 1.40× | 0.54× |
| diagonal | **1.84×** | 1.42× | 0.53× |

A scan of a whole column must stay on many lanes.
- By column puts it on one lane, and the 2D grid on four. Either way the
  scan blocks those lanes for longer than the 100 µs target, and reads wait
  behind it.
- In regime A, the ranking of the others depends on the scan cost.
  Between the two runs `b_scan` rose from 0.0117 to 0.0176 µs per cell. A
  scan of `balance` then takes 110 µs on each of the 16 lanes, which
  is above the target on every lane.

### Graph (1M edges, Zipf 1.0, 16 lanes)

**Pre-registered (an edge costs `b`, as a cell of a whole-entity read).**
No placement meets either target at any rate. The busiest vertex has
about 90,000 edges, and reading them takes longer than the target even
with no queueing:

| Placement | Read p99, no queueing |
|---|---|
| by source | 41.2 ms |
| by destination | 41.3 ms |
| 2D grid | 12.4 ms |
| banded k=4 | 12.3 ms |
| hashed by edge | 5.7 ms |
| diagonal | 5.5 ms |

**Exploratory, added after the first run and not pre-registered: an edge
costs `b_scan`, as a cell of a slice.**
- Regime A: still no placement meets 100 µs. Even the diagonal takes
  211 µs with no queueing.
- Regime B, highest rates within 1 ms:

| by source | by destination | 2D grid | banded k=4 | hashed by edge | diagonal |
|---|---|---|---|---|---|
| 0/s | 0/s | 7.9k/s | 11.3k/s | 21.9k/s | **22.1k/s** |

A single huge neighbour list is where spreading over every lane does what
nothing else does. It cuts the read time of a hub by the lane count. The
diagonal does this no better than hashing by edge, and the graph is a
secondary workload. So the result marks a niche, as the pre-registration
says, not a basis.

## Verdict

**The kill criterion is met.** On the primary workload in regime A, the
diagonal reaches 2.03× placement by row, in both runs and for every seed.
So it is not removed.

**The claim it can carry is narrower than "the basis of DiagonalDB":**
1. **What earns the gain is spreading the hot entity's cells over all
   lanes.** Hashing by cell gets 96% of it, and banded k=4 87%. The
   diagonal adds about 4% over a hash, by exact balance.
2. **It needs cheap lane requests and strong skew.** The lead holds up to
   about 1 µs per lane request and from Zipf s = 1.0 upward.
   - With a 3 µs request cost, banded k=4 leads.
   - In a cluster, the diagonal reaches half the rate of placement by row.
   - Under milder skew, banded k=4 and the 2D grid lead.
3. **It needs lanes of fixed capacity, and the engine does not have them
   yet.** Any thread can read any lane today, so a hot lane borrows the
   CPU of the others. On one machine the diagonal therefore has the
   slowest row reads (Phases 1b and 1e). The simulated 2× exists only if
   the engine pins each lane to its own core.
4. **No placement wins everywhere.** Banded k=4 is the most even:
   - 1.81× in regime A, 1.00× in regime B;
   - best at 64 lanes in a cluster;
   - best under milder skew;
   - never collapses under scans.

   It still falls to 0.62× placement by row in a cluster with uniform
   access.

### Decision

- **Placement stays a per-store choice, as it is in the engine.** No
  single placement is the basis. The project stands on the cell model,
  with placement as a tunable layer.
- **The diagonal remains the recommended placement for one deployment:**
  shard-per-core lanes in one process, under skewed access. That
  recommendation stands only if the real engine reproduces the simulated
  gain.
- **Recommended placements for the other deployments:**
  - a cluster, or any lane request above about 2 µs: banded k=4;
  - uniform access in a cluster: by row.

## Next step

**Phase 1g puts the simulated gain to the test in the engine.** It runs
the primary workload on shard-per-core lanes in the real engine:
- each lane owned by one pinned thread;
- other threads reach it only through its queue;
- by row, banded k=4, hashed by cell and diagonal compared at a fixed read
  p99.

**Criterion, fixed in advance:** the diagonal must reach at least 1.5×
placement by row, as it does in the simulation. Otherwise the diagonal is
recommended for no deployment.

## Reproduce

```
docker run --rm --cpus 4 -v C:\Python\DiagonalDB:/src -v diagonaldb-target:/target -v diagonaldb-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- placement
```

One run takes about 2.5 minutes. It loads the data set into three
stores for the calibration, then runs about 250 placement and workload
combinations.
