# Phase 1d: concurrent writers and hot entities

*Date: 2026-12-09 · Code: [`crates/diagonal-store/src/store.rs`](../crates/diagonal-store/src/store.rs), [`executor.rs`](../crates/diagonal-store/src/executor.rs), [`wal.rs`](../crates/diagonal-store/src/wal.rs), [`crates/diagonal-bench/src/hot.rs`](../crates/diagonal-bench/src/hot.rs), [`pghot.rs`](../crates/diagonal-bench/src/pghot.rs)*

Phase 1c left one criterion of four open: **hot entities**. Many clients
write to the same few entities at once. Testing that fairly needed an
engine that takes concurrent writers. Phase 1d builds that engine and runs
the test against PostgreSQL.

**Verdict:** the fourth criterion is met. DiagonalDB keeps its throughput
when writes concentrate on one entity. PostgreSQL drops to about a fifth:
- with the field in a JSONB document, as soon as several writers update
  the same row;
- with one row per field, as soon as they update the same field.

With 4 writers on one hot customer, DiagonalDB commits 1.1–1.3 million
writes per second. PostgreSQL commits 15–18 thousand when the writers share
a row, and 84 thousand when each writer has a row of its own.

Two limits are part of the result:
- Readers of a hot entity slow its writers down much more than in
  PostgreSQL, because they share the lanes' locks.
- On 4 CPUs, the placement (by row, shape rotation, diagonal) makes no
  measurable difference to writes.

All four criteria now favour DiagonalDB on this workload: speed, hot
entities, analytics, cross-model simplicity.

## What changed in the engine

### A store shared by threads

Every method of `Store` now takes `&self`, and `Store` is `Send + Sync`.
Threads share it through `&Store` or `Arc<Store>`.

| Part | Before | After |
|---|---|---|
| Lanes | owned by the store, one writer at a time | each lane behind its own read-write lock |
| Catalog (names → ids) | plain map | behind a read-write lock; shared by transactions that use only known names, held alone by one that adds names |
| Commit | `&mut self`, serial | plans outside any lane lock, then locks only the lanes its cells live on, in ascending order |
| Log | one `write` (and `fsync`) per commit | group commit: one committer writes out everything buffered, the others wait for it |
| Scans | spawned one thread per lane per query | one executor thread per lane, started with the store |
| Seal and compaction | `&mut self` | close a gate that commits pass through; reads continue meanwhile |
| Automatic compaction | rewrote every tile of a lane | size-tiered: small recent tiles merge among themselves; the large base tile is rewritten only when they have grown as large as it |

The lock order is fixed, so there are no deadlocks:
1. the seal gate;
2. the catalog;
3. the lanes, in ascending order;
4. the log.

### What a transaction does

```mermaid
flowchart LR
    A[validate paths] --> B[plan against the shared catalog]
    B -->|a name is new| C[plan again holding the catalog alone]
    B --> D[lock the lanes of its cells]
    C --> D
    D --> E[drop deletions of cells that do not exist]
    E --> F[append to the log buffer]
    F --> G[apply to the memtables, unlock]
    G --> H[make the log durable as configured]
```

**Planning** turns the operations into cells.

`set("customer/42", "profile.live.w0", 7)` writes one cell. It also deletes
two kinds of field, so the document stays well formed:
- every field inside `profile.live.w0`;
- every scalar at an ancestor path (`profile`, `profile.live`).

Before, finding them meant reading the entity's whole row. Now the catalog
keeps an ordered index of field paths, and the candidates come from a range
query on it. Deletions of cells the entity does not have are dropped once
the lanes are locked, where the answer cannot change.

**Locking** covers only the lanes of the cells written. With the diagonal,
two writers updating different fields of the same customer lock different
lanes.

**Correctness rules:**
- A transaction that adds a name holds the catalog alone until it is
  applied. No other transaction can therefore plan against a key set that
  changes under it.
- The log record is appended while the lanes are held. For any two
  transactions that write the same cell, the log order and the memtable
  order agree, so recovery replays them in the order they were applied.

### Durability is now a choice

| `Durability` | A committed transaction survives | Like |
|---|---|---|
| `Sync` (default) | a power loss: the log is `fsync`ed before `commit` returns | PostgreSQL defaults |
| `Write` | a crash of the process: the log is handed to the OS | the old `sync: false` |
| `Buffer` | nothing before the next 64 KiB block, seal, `flush` or drop; what survives is always a prefix of the commits | PostgreSQL `synchronous_commit = off` |

In all three modes, concurrent committers share one `write` and one `fsync`
(group commit).

A new `log_limit` (default 64 MiB) seals the store when the log grows. Hot
workloads overwrite the same cells, so the memtables stay small while the
log grows without bound; the old cell-count threshold never fired.

### What readers see

- **Row reads** (`row`, `get`, `document`, `out_edges`) hold every lane of
  the row at once. They see a transaction completely or not at all.
- **Scans** (`column`, `aggregate`, `nearest`, `in_edges`, `shape`) run on
  the lane executors and read each lane at its own moment, like a read
  committed scan. A scan never sees half of a cell. It may, however, see a
  transaction on one lane and not yet on another.

## Tests

The concurrency tests are in
[`crates/diagonal-store/tests/concurrent.rs`](../crates/diagonal-store/tests/concurrent.rs).

| Test | What it checks |
|---|---|
| `concurrent_writers_lose_nothing` | 4 threads, every durability mode × 3 placements: own entities, own fields of a shared entity and edges; all present, and identical after reopening |
| `a_reader_never_sees_half_a_transaction` | each transaction writes one number to 8 fields that the diagonal spreads over 8 lanes; 3 readers check that all 8 always agree |
| `concurrent_documents_stay_well_formed` | 3 writers set `p` to a number, `p.x` to a number, or `p` to a document; a reader checks that `p` is never both a scalar and a parent, and that one document's fields always appear together |
| `seals_while_writing_and_scanning` | 4 writers with a seal every 500 cells and compactions; a scanner checks that counts never go back; identical after reopening |
| `the_log_limit_seals_hot_overwrites` | 5,000 overwrites of one cell stay under a 32 KiB log |
| `a_buffered_log_is_written_on_flush_and_drop` | `Durability::Buffer` writes nothing on commit, everything on `flush` and drop |
| `small_recent_tiles_merge_without_the_base` (in `store.rs`) | size-tiered compaction keeps the deletions that still hide cells of the base tile |

All 63 tests of the workspace pass. The torn-read test did its job on the
first run, but the fault was in the test: it expected `set p.x` to replace
the document `{y, z}`. The documented behaviour is to add `x` to it.

## The hot-entity benchmark

### Setup

| | DiagonalDB | PostgreSQL |
|---|---|---|
| Data | the Phase 1c data set: 100,000 customers, 3.08M cells | the same, Phase 1c schema |
| A write | one transaction setting `profile.live.<field>` of a customer | **JSONB document:** `UPDATE customers SET profile = jsonb_set(profile, '{live,<field>}', …)`, the Phase 1c schema. **One row per field:** `INSERT INTO live (entity, field, value) … ON CONFLICT DO UPDATE`, the usual remedy for a hot row |
| Writers | threads of the process, embedded | connections, each running a PL/pgSQL procedure that commits after every write, with no client round trip |
| Readers (mixed run) | `row("customer/0")` as JSON text | the Phase 1c whole-entity query, one short transaction per read |
| Durability | `Durability::Buffer`, 16 lanes | `synchronous_commit`, `fsync` and `full_page_writes` off |
| Machine | Docker Desktop VM with 4 CPUs; each container limited to 4 CPUs | same |

Every run lasts 2 seconds. The numbers are the mean of two full runs.
Single-writer numbers varied by up to 25% between runs; the leads below
are far larger than that.

PostgreSQL is not given a worse schema than a user would choose. The
one-row-per-field table is what one does about a hot row, and it gets the
best of PostgreSQL: no row lock is shared until two writers want the same
field.

### Results: committed writes per second

| Workload | Writers | DiagonalDB by row | DiagonalDB shapes w=1 | DiagonalDB diagonal | PostgreSQL JSONB document | PostgreSQL one row per field |
|---|---|---|---|---|---|---|
| Uniform: any of 100,000 customers, any of 16 fields | 1 | 473k | 419k | 386k | 27k | 34k |
| | 2 | 569k | 610k | 616k | 52k | 60k |
| | 4 | 691k | 678k | 752k | 71k | 74k |
| 16 hot customers, any of 16 fields | 1 | 675k | 701k | 588k | 26k | 31k |
| | 2 | 669k | 878k | 963k | 56k | 58k |
| | 4 | **1.49M** | 1.13M | **1.43M** | 72k | 81k |
| 1 hot customer, each writer its own field | 1 | 852k | 812k | 723k | 27k | 33k |
| | 2 | 1.05M | 1.18M | 1.20M | 18k | 68k |
| | 4 | **1.28M** | 893k | **1.34M** | **15k** | 84k |
| 1 hot customer, all writers one field | 1 | 685k | 858k | 746k | 26k | 32k |
| | 2 | 1.05M | 1.10M | 1.21M | 20k | 26k |
| | 4 | **1.11M** | 926k | **1.08M** | **16k** | **18k** |

### The skew penalty

Throughput with 4 writers, relative to the same system on the uniform
workload. Below 1, concentrating the writes costs throughput.

| Workload (4 writers) | DiagonalDB diagonal | PostgreSQL JSONB document | PostgreSQL one row per field |
|---|---|---|---|
| uniform | 1.00 | 1.00 | 1.00 |
| 16 hot customers | 1.90 | 1.01 | 1.09 |
| 1 hot customer, own fields | 1.78 | **0.21** | 1.14 |
| 1 hot customer, one field | 1.44 | **0.23** | **0.24** |

```mermaid
xychart-beta
    title "Throughput relative to uniform writes (4 writers)"
    x-axis ["uniform", "16 hot", "1 hot, own fields", "1 hot, one field"]
    y-axis "relative throughput" 0 --> 2
    line [1.00, 1.90, 1.78, 1.44]
    line [1.00, 1.01, 0.21, 0.23]
    line [1.00, 1.09, 1.14, 0.24]
```

*Lines from top: DiagonalDB (diagonal), PostgreSQL one row per field,
PostgreSQL JSONB document.*

The two systems differ in kind here, not just in degree:
- **PostgreSQL** pays for concentrated writes.
  - Every update of a row takes the row's lock and writes a new version of
    the whole row.
  - Writers of the same row therefore queue on its lock, and throughput
    falls as writers are added: from 27k with 1 writer to 15k with 4 on the
    JSONB document.
  - Moving each field to its own row removes the queue only while the
    writers touch different fields.
- **DiagonalDB** gets faster.
  - A cell is the unit of writing, so an update rewrites one cell and locks
    one lane for well under a microsecond.
  - The hot cells stay in a small memtable that fits in the CPU cache.
  - Uniform writes keep inserting new cells into growing memtables and
    trigger seals of real data.

How much of the lead is the hot-entity effect? On uniform writes
DiagonalDB leads by about 10×. That is the cost of SQL execution, a
procedure call and the commit machinery of a server, which an embedded
store does not pay. On one hot customer the lead grows:

| Comparison (4 writers, one hot customer) | Uniform lead | Hot lead | Hot-entity effect |
|---|---|---|---|
| Own fields, vs JSONB document | 10.6× | 89× | **8.4×** |
| Own fields, vs one row per field | 10.2× | 16× | 1.6× |
| One field, vs JSONB document | 10.6× | 68× | **6.4×** |
| One field, vs one row per field | 10.2× | 60× | **5.9×** |

### Readers and writers on the same hot entity

Here 2 writers update their own fields of `customer/0`, while 2 readers
read the whole entity at the same time.

| | DiagonalDB by row | DiagonalDB shapes w=1 | DiagonalDB diagonal | PostgreSQL JSONB document | PostgreSQL one row per field |
|---|---|---|---|---|---|
| Writes per second | 292k | 278k | 154k | 13k | 51k |
| Whole-entity reads per second | 34k | 35k | 12k | 20k | 16k |
| Writes compared with 2 writers alone | −72% | −76% | −87% | −28% | −25% |

**DiagonalDB is still ahead:**
- writes: 5.5–5.7× PostgreSQL's best schema;
- reads with the shape rotation: 1.7×. This is Phase 1c's server-side
  ratio; turning cells into JSON text dominates the read.

**Concurrent readers hurt DiagonalDB much more than PostgreSQL:**
- A row read holds the read lock of every lane of the row while it copies
  the cells, and the writers wait for it.
- PostgreSQL readers take no locks a writer waits for: they read an older
  version of the row (MVCC).
- The diagonal suffers most. Its row reads lock all 16 lanes, so its
  readers are also slower than PostgreSQL's (12k against 20k).

Removing this needs versioned cells, so that a reader reads at a snapshot
without locking. That is the first item of Phase 1e.

### What the placement does on 4 CPUs: nothing measurable for writes

Under 4 writers, by row, the shape rotation and the diagonal are within
the run-to-run spread of each other on every workload. The diagonal's
promise for hot entities was that writers to different fields of one
entity would not share a lane. That held: under the diagonal they lock
different lanes. It just does not matter yet.
- A commit spends a few microseconds planning, encoding and buffering its
  log record, and well under one microsecond holding a lane.
- With 4 CPUs the lane locks are rarely contended, even when every write
  goes to one lane: by row, or all writers on one field.

A machine with many more cores would show whether the lanes become the
bottleneck. This Docker VM has 4.

Where placement matters is reading: see the mixed run above. For an agent
memory that reads entities whole, the shape rotation (5 lanes per row)
keeps the by-row read speed and spreads every shape over all lanes. It
remains the default of `diagonaldb-mcp`.

## The rest of the engine

### Phase 1b engine benchmark, rerun

The benchmark is the same, on the same machine: 100,000 customers and
16 lanes. Phase 1b numbers are in brackets; the 1d numbers are the mean of
two runs.

| Placement | `row`, 1 thread | `row`, 4 threads | `aggregate(balance)` | one day of usage | `nearest`, k=10 | `in_edges` (60,650) |
|---|---|---|---|---|---|---|
| by row | 97k (98k) | 252k (304k) | **0.34 ms** (1.3 ms) | **0.30 ms** (1.1 ms) | 3.0 ms (4.6 ms) | 6.8 ms (6.9 ms) |
| diagonal | 69k (77k) | 237k (248k) | **0.31 ms** (1.1 ms) | **0.31 ms** (1.0 ms) | 2.9 ms (4.5 ms) | 6.8 ms (6.5 ms) |
| shapes w=1 | 85k (92k) | 222k (286k) | **0.37 ms** (1.1 ms) | **0.39 ms** (1.0 ms) | 3.5 ms (4.2 ms) | 7.3 ms (6.3 ms) |

- **Column scans are 2.6–3.8× faster.**
  - Before, each scan spawned 16 threads; spawning them cost more than
    scanning 100,000 cells.
  - The executors are already running, so a scan only wakes them.
- **Single-thread row reads lose 1–10%.**
  - A row read now takes one read lock per lane of the row: 16 for the
    diagonal.
  - This is the price of reading a row atomically while others write.
- **4-thread row reads moved between 176k and 299k/s across runs.** They
  are the noisiest number in the benchmark, and Phase 1c saw the same
  spread. The means are 4–22% below Phase 1b.

### Phase 1c against PostgreSQL, rerun

One run with the 1d engine. DiagonalDB numbers, with Phase 1c in brackets:

| | DiagonalDB |
|---|---|
| sum of balance over all customers | 0.41 ms (0.99 ms) |
| sum of one day of usage | 0.30 ms (0.92 ms) |
| 10 nearest embeddings, exact | 2.95 ms (3.9 ms) |
| whole entity as JSON, 1 thread | 25.8k/s (22.6k/s) |
| one field | 1.23M/s (1.17M/s) |

The analytics lead over PostgreSQL's Phase 1c times grows:
- from 16× to 38× (sum of a column);
- from 21× to 65× (sum of one day).

PostgreSQL itself was slower in this run (23 and 29 ms), which would make
the leads larger still. We keep the Phase 1c times as the conservative
reference.

## The four criteria

| Criterion | Result | Where |
|---|---|---|
| Speed | met with a caveat: 1.5–1.7× on whole entities and 12–14× on single fields against PostgreSQL server side; with the client round trip, about 5× and 150–180× | 1c |
| Hot entities | **met**: no skew penalty against a penalty of about 5×; 16–89× the writes of PostgreSQL on one hot customer, of which 1.6–8.4× is the hot-entity effect itself | 1d |
| Analytics | met: 38–65× on aggregates, 5.7–8.5× on exact vector search; PostgreSQL wins approximate search with HNSW | 1c, 1d |
| Cross-model simplicity | met: one `row` call against a 12-line query over 3 tables; no schema | 1c |

## Next steps

| Step | What |
|---|---|
| 1e | Versioned cells (MVCC): readers read at a snapshot without lane locks, so readers never slow writers; consistent scans |
| 1e | Direct JSON output from cells (three quarters of a whole-entity read is JSON building) |
| 1e | Seals without stopping writers: freeze the memtables and build tiles in the background |
| later | An approximate vector index per lane; a machine with many cores to see when lanes become the bottleneck |

## Reproduce

Tests:

```sh
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo test --workspace
```

Hot entities, DiagonalDB only:

```sh
docker run --rm --cpus 4 -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- hot
```

Against PostgreSQL. Start the server as in Phase 1c:

```sh
docker run -d --name diagonaldb-pg --cpus 4 --shm-size=1g -e POSTGRES_HOST_AUTH_METHOD=trust -v diagonaldb-pgsock:/var/run/postgresql pgvector/pgvector:pg17 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c shared_buffers=1GB -c max_wal_size=4GB -c work_mem=64MB -c max_parallel_workers_per_gather=4
```

Then run the benchmark:

```sh
docker run --rm --cpus 4 -v ${PWD}:/src -v diagonaldb-target:/target -v diagonaldb-pgsock:/var/run/postgresql -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench --features postgres -- postgres-hot
```
