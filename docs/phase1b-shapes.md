# Phase 1b: five shapes, the shape rotation, and an MCP server

*Date: 2026-12-09 · Crates: [`diagonal-store`](../crates/diagonal-store), [`diagonal-mcp`](../crates/diagonal-mcp)*

Phase 1a stored fields, JSON documents and graph edges in one matrix.
Phase 1b completes the model and makes it usable by an agent:

1. **All five shapes are first-class.** Every key belongs to one shape:
   - **table**: a top-level field;
   - **json**: a field inside a document;
   - **graph**: an edge;
   - **vector**: an embedding, stored as one cell;
   - **history**: one time bucket of a series.
2. **The shape rotation is a placement.** `Placement::Shapes(w)` stores the
   cells of shape `s` of entity `r` on lane `r + s·w + (column mod w)`. This
   is the layout from the author's sketch: each row holds the five shapes
   in order, and each next row shifts them by one lane.
3. **The two directions are the API.**
   - `row(entity)` returns everything about one entity.
   - `column(path)`, `column_of(key)` and `shape(shape)` return one key or
     one shape across all entities.
   - `nearest` and `aggregate` also read along a column.
4. **An MCP server** (`diagonaldb-mcp`) lets an AI agent use the store as
   its memory.

![Store diagonally, read by row or by column](img/principle.svg)

## The shape rotation

```text
lane:        r    r+1   r+2    r+3     r+4        (mod N, w = 1)
entity r:  TABLE  JSON  GRAPH  VECTOR  HISTORY
entity r+1:       TABLE JSON   GRAPH   VECTOR  HISTORY
```

| Placement | Lanes per row read | Lanes per column read | Every lane holds every shape |
|---|---|---|---|
| by row | 1 | all | yes |
| diagonal | all (16) | all | yes |
| **shapes, w = 1** | **5** | **all** | **yes** |
| shapes, w | 5·w | all | yes |

The width `w` is the same dial as the band width `k` of Phase 0b:
- `w = 1` keeps a row read to 5 lanes;
- a larger `w` spreads a very wide entity (a hub with millions of edges)
  over more lanes.

## API

```rust
let mut tx = Tx::new();
tx.set("customer/42", "plan", "pro")                          // table
  .set_doc("customer/42", "ticket", ticket_json)              // json
  .link("customer/42", "bought", "product/9")                 // graph
  .set_vector("customer/42", "embedding", vec![0.12, -0.4])   // vector
  .record("customer/42", "usage", 20431, 340);                // history (day 20431)
db.commit(tx)?;

db.row("customer/42");                     // everything, all five shapes
db.column("plan")?;                        // one field, all entities
db.shape(Shape::Graph);                    // one shape, all entities
db.nearest("embedding", &query, 10);       // most similar embeddings
db.aggregate_of(&Key::Series { name: "usage".into(), bucket: 20431 }); // one day, all entities
db.history("customer/42", "usage");        // one entity's series
```

## MCP server: DiagonalDB as an agent's memory

```mermaid
sequenceDiagram
    participant A as AI agent (Claude)
    participant M as diagonaldb-mcp
    participant S as Store (Entity Matrix)
    A->>M: initialize, tools/list
    M-->>A: 11 tools: row, column, shape, get, write, in_edges, out_edges, aggregate, nearest, history, stats
    A->>M: tools/call write {ops: [set, set (document), link, set_vector, record]}
    M->>S: one atomic transaction (WAL, then memtables)
    A->>M: tools/call row {entity: "customer/42"}
    M->>S: row read: 5 lanes
    M-->>A: fields + documents + edges + embedding + history, one JSON
```

The server speaks JSON-RPC 2.0 over stdio, one message per line. Tool
errors (a bad path, a missing argument) come back as tool results with
`isError: true`, so the agent can correct itself; a transaction with one bad
operation writes nothing.

**Use it from Claude Code:**

```powershell
docker build -t diagonaldb-mcp .
```

```powershell
claude mcp add diagonaldb -- docker run -i --rm -v diagonaldb-data:/data diagonaldb-mcp
```

Data lives in the Docker volume `diagonaldb-data` and survives restarts.
End-to-end check through the image:
1. Session 1 wrote an entity in all five shapes.
2. The container stopped.
3. Session 2 read it back whole with `row` and found it with `in_edges`.

## Measured: 100,000 customers, all five shapes

The data is the same as in Phase 1a, plus a 32-dimension embedding and 7 days of usage history per customer. That is 3.08 million cells on 16 lanes, 4 hardware threads, `fsync` off.

The benchmark ran twice. Results vary by about ±10–15% between runs on this laptop, so the table shows the average of the two runs.

| Placement | Lanes per row | `row`, 1 thread | `row` p99 | `row`, 4 threads | `in_edges` of top product (60,650 buyers) | `aggregate(balance)` | one day of usage | `nearest`, k=10 | lane imbalance |
|---|---|---|---|---|---|---|---|---|---|
| by row | 1 | **98k/s** | **21.6 µs** | **304k/s** | 6.9 ms | 1.3 ms | 1.1 ms | 4.6 ms | 1.01× |
| diagonal | 16 | 77k/s | 26.6 µs | 248k/s | 6.5 ms | 1.1 ms | 1.0 ms | 4.5 ms | 1.00× |
| **shapes, w = 1** | **5** | **92k/s** | 23.4 µs | 286k/s | 6.3 ms | 1.1 ms | 1.0 ms | 4.2 ms | 1.00× |

Ingest was about 640k cells/s for every placement. Storage was 9.6 bytes per cell, because the embeddings take 4 bytes per dimension. Sealing and compaction took 0.55–0.67 s.

```mermaid
xychart-beta
    title "Whole-entity reads per second, 1 thread (thousands, mean of 2 runs)"
    x-axis ["by row (1 lane)", "diagonal (16 lanes)", "shapes w=1 (5 lanes)"]
    y-axis "k rows/s" 0 --> 110
    bar [98, 77, 92]
```

### What it says

1. **The shape rotation recovers most of the fan-out cost.** A row read in
   the shape layout touches 5 lanes instead of 16. It runs 6% behind by-row
   placement, against 21% for the pure diagonal.
2. **Column reads stay the same.** `in_edges`, `aggregate`, one day of
   usage and `nearest` are equal across placements, within noise. Every
   column still spans every lane.
3. **Balance stays perfect.** Every lane holds every shape, and storage is
   even (1.00×).
4. **Vectors and history are ordinary columns.** A k=10 similarity search
   over 100k embeddings takes about 4 ms (exact, brute force). A sum over
   one day of everyone's usage takes about 1 ms. Neither needs a separate
   system.
5. **What this does not show yet.** All lanes are in one process and read
   through shared memory. The diagonal's advantage under hot and wide
   entities, measured in Phase 0, needs lanes that are separate units: an
   executor per lane, a disk per lane or a node per lane. The comparison
   with PostgreSQL (Phase 1c) decides whether the model pays off for a
   real agent workload.

## Next steps

| Step | What |
|---|---|
| 1c | The same agent-memory workload on PostgreSQL (tables + JSONB + an edge table + pgvector), compared on speed, hot entities, analytics and the amount of query code |
| 1d | An executor thread per lane, and hot-entity workloads in the engine |
| later | Vector index for large collections, column parity on real disks, a query language over `row` and `column` |

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- engine
```
