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

RESULTS
