# Phase 1e: versioned cells, snapshot reads, direct JSON

*Date: 2026-12-09 · Code: [`crates/diagonal-store/src/lane.rs`](../crates/diagonal-store/src/lane.rs), [`snapshot.rs`](../crates/diagonal-store/src/snapshot.rs), [`store.rs`](../crates/diagonal-store/src/store.rs), [`wal.rs`](../crates/diagonal-store/src/wal.rs), [`json.rs`](../crates/diagonal-store/src/json.rs)*

Phase 1d met all four criteria, with one weakness: readers of a hot entity
slowed its writers down far more than in PostgreSQL. With 2 writers and
2 readers on one customer, the diagonal lost 87% of its writes, against
about 25% for PostgreSQL. The readers held the lanes' locks while they
read.

Phase 1e removes that weakness with three changes:
- **Versioned cells.** Every commit gets a timestamp and every cell it
  writes becomes a version. Reads see a snapshot; they hold a lane only to
  copy its few recent cells.
- **Seals that do not stop writers.** A seal holds commits off only for a
  cut that freezes the memtables and switches the log file.
- **Direct JSON output.** `row_json` writes an entity's JSON straight from
  its cells, without building a view or a JSON tree.

**Verdict:** readers no longer hold writers up. With 2 writers and
2 readers on one hot customer, DiagonalDB keeps 67–73% of its write
rate, about what PostgreSQL keeps:
- writes: 800–860 thousand per second against 154–292 thousand in
  Phase 1d, and 19× PostgreSQL's best schema;
- whole-entity reads at the same time: 57–67 thousand per second against
  12–35 thousand in Phase 1d, and 3.3× PostgreSQL's best.

Direct JSON output nearly doubles whole-entity reads: 46 thousand per
second against 26 thousand in Phase 1d, 9.7× PostgreSQL with the client
round trip and 2.9× PostgreSQL server side (1.7× in Phase 1c). Write
throughput without readers is unchanged within run-to-run spread.

**What this phase says about the diagonal:** nothing in its favour. Every
gain above comes from the engine (versions, lock-free tile reads, direct
JSON) and holds for every placement. Once readers stopped holding lanes,
the three placements ended within 8% of each other in the mixed run. On
this single 4-CPU machine the diagonal still has the slowest row reads and
no faster scans. See [the diagonal question](#the-diagonal-question).

## What changed in the engine

### Versions and snapshots

| Part | Phase 1d | Phase 1e |
|---|---|---|
| Memtable cell | one value | the newest version inline, and behind it the older versions that running reads may still need |
| Commit timestamp | none | the number of the commit's log record, taken while it holds its lanes |
| Visibility | a commit is visible once its lanes are unlocked | `visible`: the newest timestamp below which every commit has ended; a commit ends before it unlocks its lanes |
| Row read | holds every lane of the row at once | takes a snapshot; holds each lane in turn, only to copy the row's recent cells; reads tiles without a lock |
| Scan | holds each lane while scanning it; consistent per lane only | takes a snapshot; holds each lane only to copy the column's recent cells; consistent across all lanes |
| Old versions | none | dropped on the next write of the cell once no registered snapshot can see them |

```mermaid
flowchart LR
    subgraph Lane
        M[memtable: versions] --> F[frozen memtable, during a seal]
        F --> T[tiles: newest value, never change]
    end
    R[read at snapshot s] -->|lock: copy versions at or before s| M
    R -->|lock: copy versions at or before s| F
    R -->|no lock| T
    W[commit at timestamp t] -->|lock: add version t| M
```

**Timestamps.** A commit's timestamp is the number of its log record.
The number is given out under the log's mutex while the commit holds its
lanes. For two transactions that write the same cell, the timestamp order,
the log order and the memtable order are therefore the same. The record
number costs no extra shared counter.

**Visibility.** Commits end out of order. A ring of 256 slots, each on its
own cache line, records which timestamps have ended. `visible` moves
forward over ended commits without a lock; whichever commit ends last
pushes it. A new read takes `visible` as its snapshot.

**When `commit` returns, every later read sees it.** The commit waits until
`visible` has reached its timestamp. Commits end inside their lane locks,
so that wait is almost always zero (see the measurements below).

**Registered snapshots.** Every read registers its snapshot in one of 16
stripes, each on its own cache line; a thread always uses the same stripe.
Each stripe publishes its oldest snapshot in an atomic, so a writer finds
the **horizon** (the oldest snapshot any read may hold) with 17 atomic
loads and no lock. When a writer adds a version, it drops every version
older than the newest one at or before the horizon.

The race between a reader that is registering and a writer that computes
the horizon is closed by order:
1. the reader publishes 0 in its stripe;
2. then it reads `visible`;
3. then it publishes its snapshot.

A writer that missed step 1 read `visible` before the reader did, so its
horizon is no newer than the reader's snapshot.

### Seals that do not stop writers

```mermaid
sequenceDiagram
    participant W as writers
    participant S as sealing thread
    participant R as readers
    S->>W: cut: hold commits off
    S->>S: freeze every memtable, switch to a new log file
    S->>W: let commits go on (into new memtables, new log file)
    S->>S: build tiles from the frozen memtables (lane executors)
    S->>S: write catalog and MANIFEST (commit point)
    S->>R: wait until no read is older than the cut
    S->>S: swap tiles in for the frozen memtables
    S->>S: delete the older log files
```

- **The cut is short:** freezing a memtable moves it aside, and switching
  the log opens a new file. Commits wait for nothing else.
- **The log is a sequence of files** `wal-NNNNNNNNNN.log`. The frozen
  memtables hold exactly the records of the files before the cut, so those
  files are deleted once the manifest lists the tiles. A crash in between
  leaves them to be replayed over the new tiles; that is harmless, as
  before. `wal.log` from earlier versions is read as file 0.
- **Tiles hold one value per cell, the newest.** A tile therefore replaces
  its frozen memtable only once no read is older than the cut. Reads take
  microseconds, so this wait is short.
- **Writers do not outrun seals.** A writer that finds the limit reached
  while another thread seals goes on. Only a writer that finds the
  memtables at twice the limit waits for the seal.
- **Compaction no longer holds commits off.** It merges tiles that never
  change, and swaps the result in under the lane lock. A scan still
  reading an old tile keeps it in memory until it finishes.

### Direct JSON output

A whole-entity read used to build an `EntityView` (maps, a JSON tree from
the field paths), then turn it into text. `row_json` writes the same text
directly:
- field paths are parsed once, when the catalog learns them, and kept;
- the entity's leaves are sorted by path segment;
- containers are opened and closed as the sorted paths enter and leave
  them; missing array elements become `null`, as in the tree.

The output is byte for byte the text of `row(..).to_json()`. A test checks
this from memtables, from tiles, and from both mixed. `diagonaldb-mcp`
answers `row` with it.

## Tests

| Test | What it checks |
|---|---|
| `scans_are_snapshots_across_lanes` | 4 writers move money among their own accounts while seals and compactions run every few hundred cells; 2 readers check that every `aggregate` and every `column` sum is exactly the total; each writer reads its balances back right after committing (a returned commit is visible) |
| `a_reader_never_sees_half_a_transaction` (1d) | still passes: row reads at a snapshot instead of holding every lane |
| `seals_while_writing_and_scanning` (1d) | still passes with seals that run while writers go on |
| `row_json_matches_the_view` | escaped keys, arrays with gaps, empty containers, edges, vectors and series; from memtables, tiles and both |
| `a_single_file_log_of_earlier_versions_is_read` | a store written by an earlier version opens, takes writes, and deletes `wal.log` on its first seal |
| `versions_keep_what_snapshots_can_see` (unit) | which versions a write drops for a given horizon |
| `visible_is_exact_under_threads` (unit) | 4 threads end 80,000 commits; `visible` ends at exactly 80,000 |
| `writes_trees_as_unflatten_prints_them` (unit) | the streaming writer against the JSON tree |

All 71 tests of the workspace pass. The concurrency tests passed 10 runs
in a row in release mode.

## Getting the cost of versions down

The first working version cost writes up to 30%. With 4 writers on one
field of one customer, the diagonal committed 700k writes per second.
Phase 1d, measured the same day, committed 1.01M. We switched parts off
one at a time and measured each (4 writers, diagonal):

| Variant | Uniform | 16 hot customers | One hot field |
|---|---|---|---|
| Phase 1d, same day | 585k | 1.26M | 1.01M |
| first 1e version | 525k | 1.03M | 739k |
| without keeping old versions (not correct; for measurement only) | 522k | 1.14M | 899k |
| without waiting until the commit is visible (not correct; for measurement only) | 458k | 1.19M | 881k |
| without both | 573k | 1.25M | 918k |

**Two causes, two changes:**

**1. Waiting for visibility.**
- **Cause:** a commit ended (became visible) after it let go of its lanes.
  Letting go of a contended lock wakes the next writer through a system
  call. That writer then committed, and waited for the previous commit to
  return from the call and end.
- **Change:** commits now end while they still hold their lanes. The next
  writer of the same lanes always finds the previous commit ended.

**2. Old versions.**
- **Cause:** the horizon was computed before the lanes were taken. While a
  writer waited for a lane, the horizon went stale, so every write kept
  several needless old versions.
- **Change:** the horizon is now computed under the lanes.

**Smaller changes:**
- Versions of a cell reuse their memory, so an overwrite allocates
  nothing.
- The commit timestamp comes from the log record number, so there is no
  shared counter.
- The visibility slots sit on separate cache lines.

After these changes, 4-writer throughput matches Phase 1d within
run-to-run spread (next table).

## The hot-entity benchmark, rerun

Setup as in [Phase 1d](phase1d-concurrency.md#setup):
- 100,000 customers;
- one transaction per write of `profile.live.<field>`;
- 2-second runs, 16 lanes, `Durability::Buffer`;
- PostgreSQL 17 with `synchronous_commit` and `fsync` off;
- 4 CPUs.

Numbers are the mean of two full runs.

### Readers and writers on the same hot entity

2 writers update their own fields of `customer/0`; 2 readers read the
whole entity as JSON at the same time.

| | DiagonalDB by row | DiagonalDB shapes w=1 | DiagonalDB diagonal | PostgreSQL JSONB document | PostgreSQL one row per field |
|---|---|---|---|---|---|
| Writes per second, 1e | **798k** | **859k** | **863k** | 14.5k | 45.8k |
| Writes per second, 1d | 292k | 278k | 154k | 13k | 51k |
| Whole-entity reads per second, 1e | **64k** | **67k** | **57k** | 20.5k | 13.3k |
| Whole-entity reads per second, 1d | 34k | 35k | 12k | 20k | 16k |
| Writes compared with 2 writers alone, 1e | −33% | −27% | −30% | −21% | −6% |
| Writes compared with 2 writers alone, 1d | −72% | −76% | −87% | −28% | −25% |

**Readers cost DiagonalDB writers about 30%.** That is now in PostgreSQL's
range. The PostgreSQL one-row-per-field numbers with 2 writers alone
varied between 38k and 60k across the two runs, so its −6% is uncertain.

**Leads over PostgreSQL's best schema:**
- writes: 19× (863k against 45.8k);
- reads: 3.3× (67k against 20.5k).

```mermaid
xychart-beta
    title "2 writers + 2 readers on one hot customer: writes per second (thousands)"
    x-axis ["by row 1d", "by row 1e", "shapes 1d", "shapes 1e", "diagonal 1d", "diagonal 1e", "PG JSONB", "PG row/field"]
    y-axis "thousand writes per second" 0 --> 900
    bar [292, 798, 278, 859, 154, 863, 14.5, 45.8]
```

### Writers alone (4 writers)

| Workload | DiagonalDB by row | DiagonalDB shapes w=1 | DiagonalDB diagonal | PostgreSQL JSONB document | PostgreSQL one row per field |
|---|---|---|---|---|---|
| Uniform: any of 100,000 customers, any of 16 fields | 488k | 436k | 559k | 70.7k | 76.0k |
| 16 hot customers, any of 16 fields | 1.13M | 1.13M | 997k | 64.8k | 85.0k |
| 1 hot customer, each writer its own field | 815k | 945k | **1.19M** | **14.6k** | 49.8k |
| 1 hot customer, all writers one field | 875k | 873k | 864k | **14.6k** | **19.5k** |

**Same-day comparison with Phase 1d** (diagonal, 4 writers, 1d in brackets):
- uniform: 559k (585k);
- 16 hot customers: 997k (1.26M);
- own fields: 1.19M (1.32M);
- one field: 864k (1.01M).

These differences are within the spread between runs, which reaches 25%
on this machine:
- one 1e run gave 1.05M for 16 hot customers;
- another gave 959k on one field.

The fourth criterion stands as in Phase 1d: no skew penalty, against a
penalty of about 5× for PostgreSQL.

## Phase 1c against PostgreSQL, rerun

Means of two runs with the 1e engine; Phase 1c numbers in brackets.

| Question | DiagonalDB | PostgreSQL | Lead |
|---|---|---|---|
| Load everything | 7.7 s | 20.0 s | 2.6× |
| Disk | 30 MB | 285 MB | 9.6× smaller |
| Whole entity as JSON, 1 thread | **46.3k/s** (22.6k/s) | 4.75k/s | **9.7×** |
| Whole entity, p99 | 50 µs | 390 µs | 7.8× |
| Whole entity as JSON, 4 threads | 130k/s | 17.5k/s | 7.4× |
| Whole entity, PostgreSQL server side only | 46.3k/s | 16.0k/s | **2.9×** (1.7×) |
| One field of one entity | 1.03M/s | 7.25k/s | 142× |
| One field, PostgreSQL server side only | 1.03M/s | 89k/s | 11.6× |
| Who bought the top product (60,650 buyers) | 22.1 ms | 29.5 ms | 1.3× |
| Sum of balance over all customers | 0.40 ms (0.99 ms) | 15.2 ms | 38× |
| Sum of one day of usage | 0.32 ms (0.92 ms) | 19.8 ms | 62× |
| 10 nearest embeddings, exact | 3.2 ms (3.9 ms) | 23.8 ms | 7.5× |
| One field of every entity (`plan`) | 42.4 ms | 46.1 ms | 1.1× |

With an HNSW index PostgreSQL still wins approximate nearest search:
0.84–0.90 ms, with recall 5/10 and 10/10 in the two runs.

**Whole-entity reads:**
- 1.8× Phase 1d (25.8k/s);
- 2.0× Phase 1c.

Direct JSON output accounts for this. The server-side lead over
PostgreSQL grows from 1.7× to 2.9×.

## Phase 1b engine benchmark, rerun

Same benchmark and machine: 100,000 customers, 16 lanes. Means of two runs.

| Placement | `row`, 1 thread | `row` p99 | `row`, 4 threads | `aggregate(balance)` | one day of usage | `nearest`, k=10 | `in_edges` (60,650) |
|---|---|---|---|---|---|---|---|
| by row | **100k** | **20 µs** | **327k** | 0.31 ms | 0.30 ms | 3.0 ms | 6.9 ms |
| diagonal | 66k | 30 µs | 201k | 0.41 ms | 0.36 ms | 4.2 ms | 7.0 ms |
| shapes w=1 | 90k | 23 µs | 290k | 0.39 ms | 0.35 ms | 3.1 ms | 7.1 ms |

`main` (Phase 1d) measured on the same day:
- `row` with 1 thread: 95k, 60k and 85k;
- scans within ±10% of the table.

The engine changes did not slow reads; row reads came out 5–10% faster.

## The diagonal question

This phase was not about placement, but its numbers bear on it. The case
for DiagonalDB rests on three separate claims:

1. **One model for every shape of data** (cells of one matrix).
2. **Column reads** (a key across all entities) as a first-class access
   path.
3. **The diagonal placement** of cells over lanes.

The first does not imply the others.

**What our numbers show on one machine:**

| Measurement | Best placement | The diagonal |
|---|---|---|
| Leads over PostgreSQL (1c, 1e) | measured on `shapes w=1` | not involved |
| Row reads (1b, 1e) | by row, 100k/s | slowest, 66k/s (−34%) |
| Column scans (1d, 1e) | by row, within 30% of the others | no faster |
| Writes, uniform and hot (1d, 1e) | no consistent winner | no consistent advantage |
| Readers and writers on one hot entity (1e) | all three within 8% | no advantage once reads stopped holding lanes |

The leads over PostgreSQL come from the engine, not from the diagonal:
- embedded, with no client round trip;
- cells kept in per-column segments;
- an executor per lane;
- now versions and direct JSON output.

Where the diagonal has shown an advantage, it was outside a single real
machine:
- the Phase 0g graph simulation (popular vertices spread over all lanes);
- the parity analyses of Phase 0e.

**The one property only the diagonal has:** a popular entity *and* a
popular column are both spread over all lanes.
- Placing by row puts a hot entity on one lane.
- Placing by column puts a hot column on one lane.

That matters only when lanes are independent resources with a fixed
capacity of their own (machines, disks), and access is skewed. Here, on
4 CPUs that every lane shares, the lane was never the bottleneck. The
price is fan-out: a row read touches every lane, so its tail latency
follows the slowest one.

**Decision:** the diagonal must earn its place before the project grows.
The next phase is an experiment with a kill criterion fixed in advance:
- independent lanes with fixed capacity;
- skewed entity and column popularity;
- by row, banded and diagonal compared at a fixed row-read p99.

If the diagonal does not beat placement by row by at least 1.5× in
throughput there, it stops being presented as the basis of the design. It
stays one placement option, and the project stands on the cell model.

## The four criteria

| Criterion | Result | Where |
|---|---|---|
| Speed | met: 2.9× on whole entities and 11.6× on single fields against PostgreSQL server side; with the client round trip, 9.7× and 142× | 1c, 1e |
| Hot entities | met: no skew penalty against about 5×; now also with readers on the hot entity (19× PostgreSQL's writes, 3.3× its reads) | 1d, 1e |
| Analytics | met: 38–62× on aggregates, 7.5× on exact vector search; PostgreSQL wins approximate search with HNSW | 1c, 1e |
| Cross-model simplicity | met: one `row` call against a 12-line query over 3 tables; no schema | 1c |

None of the four depends on the diagonal placement (see above).

## Next steps

| Step | What |
|---|---|
| 1f | The diagonal question: independent lanes of fixed capacity, skewed popularity of entities and columns, by row vs banded vs diagonal at a fixed row-read p99; kill criterion 1.5× |
| later | An approximate vector index per lane; a machine with many cores |

## Reproduce

Tests:

```sh
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo test --workspace
```

Benchmarks: start PostgreSQL as in [Phase 1d](phase1d-concurrency.md#reproduce), then:

```sh
docker run --rm --cpus 4 -v ${PWD}:/src -v diagonaldb-target:/target -v diagonaldb-pgsock:/var/run/postgresql -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench --features postgres -- postgres-hot postgres engine
```
