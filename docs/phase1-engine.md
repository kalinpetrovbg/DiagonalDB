# Phase 1a: the Entity Matrix storage engine

*Date: 2026-12-09 · Crate: [`crates/diagonal-store`](../crates/diagonal-store) · No dependencies outside the Rust standard library*

Phase 1 turns the simulations of Phase 0 into a real engine. This first step
is a single-machine store that keeps the **Entity Matrix**
([matrix-model.md](matrix-model.md)) on disk: fields, JSON documents and
graph edges as cells of one sparse matrix, placed on lanes by the diagonal
rule, with a write-ahead log, sealed tiles, compaction and crash recovery.

![The Entity Matrix: documents on the diagonal, relationships off it](img/entity-matrix.svg)

## The API

```rust
use diagonal_store::{Json, Options, Store, Tx};

let mut db = Store::open("data", Options::default())?;
let mut tx = Tx::new();
tx.set("customer/42", "plan", "pro")                       // relational field
  .set_doc("customer/42", "ticket", Json::parse(r#"{"status":"open","items":[{"sku":"A7"}]}"#)?)
  .link("customer/42", "bought", "product/9");             // graph edge
db.commit(tx)?;                                            // atomic, logged

db.entity("customer/42");               // everything about it: fields, documents, edges
db.document("customer/42", "ticket");   // one document, rebuilt from its cells
db.get("customer/42", "ticket.items[0].sku");
db.column("plan");                      // one key across all entities
db.in_edges("product/9", "bought");     // who bought it: a column read
db.out_edges("customer/42", None);      // what it points to: a row read
db.aggregate("balance");                // count/sum/min/max, one thread per lane
```

| Operation | Matrix terms | Lanes touched (diagonal) |
|---|---|---|
| `set`, `set_doc`, `link` | write cells `(entity, key)` | the lane of each cell |
| `entity`, `document`, `out_edges` | read a row | all lanes |
| `column`, `in_edges`, `aggregate` | read a column | all lanes |

Writes replace whole subtrees: storing a document at `ticket` deletes every
old cell at `ticket` or inside it, and setting `p.x` deletes a scalar stored
at `p`. Keys are typed: a field path (`profile.address.city`, with `\`
escaping `.`, `[`, `]` in JSON keys) or an edge (`bought → product/9`).

## Architecture

```mermaid
flowchart LR
    TX["Tx<br/>set / set_doc / link / remove"] --> R["Resolve<br/>names → row ids, keys → column ids,<br/>documents → one cell per leaf,<br/>replaced subtrees → deletions"]
    R --> WAL["wal.log<br/>one CRC-checked record per commit"]
    WAL --> MEM["Memtables<br/>lane = (row + col) mod N"]
    MEM -->|"threshold reached:<br/>seal, one thread per lane"| TILES[("lane-NNN/tile-*.dt<br/>column segments + row index")]
    TILES -->|"more than max_tiles:<br/>compact, one thread per lane"| TILES
    MEM -. "reads merge" .- READ["Row read · column read · aggregate"]
    TILES -. "reads merge" .- READ
```

### Files

```text
data/
├── MANIFEST                     layout (lanes, placement), catalog file, tiles of every lane; CRC
├── catalog-0000000012.bin       entity names ↔ row ids, keys ↔ column ids; CRC
├── wal.log                      commits since the last seal
├── lane-000/tile-0000000012.dt  column segments: rows as delta varints, values; CRC
├── lane-001/tile-0000000012.dt
└── ...
```

A tile holds the cells one lane received between two seals, grouped by
column, so a column read is one sorted segment per lane. When it is loaded,
a row index is built: an array indexed by row id gives each row's cells
directly, so a row read costs one lookup per lane, not a search.

### Durability and recovery

```mermaid
sequenceDiagram
    participant S as Store
    participant L as Lane threads
    participant D as Disk
    S->>L: seal: build one tile per lane
    L->>D: write tile files (temp name, fsync, rename)
    S->>D: write catalog-SEQ.bin
    S->>D: write MANIFEST (temp, fsync, rename)
    Note over S,D: commit point: the new tiles are now part of the store
    S->>D: empty wal.log
    Note over S,D: on open: load MANIFEST, catalog and tiles,<br/>delete files the MANIFEST does not list,<br/>replay wal.log, cut a torn last record
```

- A crash **before** the MANIFEST is written leaves new tile files that the
  next open deletes; the log still has every commit.
- A crash **after** it but before the log is emptied replays commits that
  the tiles already hold. Every write sets or deletes a cell, so replaying it
  is harmless; catalog entries that already exist are checked and skipped.
- A crash **while writing** a log record leaves a record whose length or CRC
  does not match; it is cut off on open.
- A bad path in a transaction is rejected before anything changes.

Tests cover each of these (`crates/diagonal-store/tests/store.rs`), plus a
randomized check of writes, deletions, seals, compaction and reopening
against a plain map, under the diagonal, banded and by-row placements.

## Measured: agent memory, 100,000 customers

The `engine` bench mode loads a synthetic agent memory and then reads it
back. Each customer has:

- 4 fields;
- a profile document (age, address, tags);
- a ticket document (status, priority, 1–3 items);
- 8 `bought` edges to 5,000 products (Zipf 1.0);
- with probability 30%, a `referred` edge to an earlier customer.

That is 2.28 million cells, stored with 16 lanes on 4 hardware threads (Docker on a laptop), with `fsync` off. The numbers are wall-clock times.

| Placement | Ingest | Seal + compact | Disk per cell | Lane imbalance | Reopen | Entity read, 1 thread | Entity p99 | Entity read, 4 threads | Field get | In-edges of the top product (60,712 buyers) | `sum(balance)` |
|---|---|---|---|---|---|---|---|---|---|---|---|
| by row | 516k cells/s | 500 ms | 6.0 B | 1.00× | 262 ms | **116k/s** | 29.4 µs | **358k/s** | 1.55M/s | 5.6 ms | 1.6 ms |
| banded k=4 | 493k cells/s | 493 ms | 6.0 B | 1.00× | 132 ms | 106k/s | **19.0 µs** | 268k/s | 1.51M/s | 6.1 ms | 2.4 ms |
| diagonal | 496k cells/s | 432 ms | 6.0 B | 1.00× | 142 ms | 91k/s | 21.8 µs | 263k/s | 1.55M/s | 5.4 ms | **1.2 ms** |

```mermaid
xychart-beta
    title "Whole-entity reads per second (1 thread, thousands)"
    x-axis ["by row", "banded k=4", "diagonal"]
    y-axis "k entities/s" 0 --> 130
    bar [116, 106, 91]
```

### What it says

1. **The Entity Matrix works as one store for three data shapes.** In one
   engine, ingest runs at about 500k cells/s. Reading a whole customer
   (fields, two documents and its edges, rebuilt as JSON) takes about
   10 µs. Who bought a product takes 5.4 ms for 60,712 buyers, and a sum
   over 100k customers takes 1.2 ms.
2. **The storage is compact.** Cells take 6 bytes on disk on average,
   including row ids, values and checksums, before any compression.
3. **The diagonal's fan-out still costs on row reads, but less.** A
   whole-entity read on the diagonal asks all 16 lanes. The first version of
   the row path searched every lane; with a direct row index per tile and a
   no-allocation fast path, diagonal reads went from 41k/s to 91k/s. They
   are now 22% behind by-row in one thread and 27% behind in four, with a
   lower p99.
4. **This data set has no hotspots, so nothing pays for the fan-out yet.**
   Each customer has a similar number of cells, so even by-row placement is
   perfectly balanced (1.00×). The diagonal's advantages measured in
   Phase 0 need either rows of very different sizes or one execution thread
   per lane:
   - balanced storage when rows differ in size (the `the_diagonal_spreads_a_wide_entity` test: 1000 edges of one hub, 1.00× on the diagonal, 4.00× by row);
   - parallel reads of one hot entity;
   - parity in both directions.
   In this phase all threads read all lanes through shared memory.

This is the honest baseline the next steps must improve on.

## Next steps

| Step | What | Why |
|---|---|---|
| 1b | One executor thread per lane, reads split by lane | Makes lanes real units of parallelism and balance, as in the Phase 0 simulator; a hot or wide entity is read by every core at once |
| 1b | MCP server over the store | An AI agent uses the Entity Matrix as its memory directly |
| 1c | Same agent-memory workload on PostgreSQL (JSONB + edge table + recursive queries) | The decisive comparison: speed, and how much simpler cross-model queries are |
| 1d | Column parity across lanes, lane = disk | Phase 0e's failure-transparent reads on real files |

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- engine
```
