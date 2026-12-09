# The Entity Matrix: one model for tables, documents, graphs and vectors

*Concept proposal · 2026-12-09 · First evidence: Phase 0g (graphs), below*

## 1. The problem

An AI agent's memory is not one kind of data. For a single customer it
needs:

- **facts**: name, plan, balance (relational);
- **documents**: support tickets, notes, tool outputs as nested JSON;
- **relationships**: bought this product, referred that customer, works at
  that company (graph);
- **meaning**: an embedding of everything above (vector);
- **history**: usage per day, every change ever made (time series).

Today that means five systems: PostgreSQL, MongoDB, Neo4j, a vector database
and a time-series database, glued together by pipelines that copy data
between them and drift out of sync. Every agent query that crosses two of
them ("customers similar to this one, connected to that partner, whose last
ticket mentions refunds") becomes application code.

## 2. The idea: everything is one sparse matrix

Every one of those shapes is the same thing: a matrix whose **rows are
entities** and whose **columns are keys**. Only the kind of key changes.

```mermaid
flowchart LR
    subgraph Shapes["What the agent stores"]
        R["Relational<br/>customer.plan = 'pro'"]
        D["Document<br/>ticket.items[2].sku = 'A7'"]
        G["Graph<br/>customer 42 → bought → product 9"]
        V["Vector<br/>embedding[17] = 0.031"]
        T["Time series<br/>usage@2026-12-09 = 340"]
    end
    subgraph Matrix["One Entity Matrix: cell (entity, key) → value"]
        K1["key = attr:plan"]
        K2["key = path:ticket.items[2].sku"]
        K3["key = edge:bought:product/9"]
        K4["key = dim:17"]
        K5["key = time:2026-12-09"]
    end
    R --> K1
    D --> K2
    G --> K3
    V --> K4
    T --> K5
    Matrix --> L["Diagonal placement<br/>lane = (row + column) mod N<br/>+ column parity"]
```

| Shape | Rows | Columns (keys) | Density |
|---|---|---|---|
| Relational | entities | attributes | dense, few columns |
| Document | entities | JSON paths | sparse, columns appear on the fly |
| Graph | entities | other entities (per edge type) | very sparse, power-law |
| Vector | entities | dimensions | dense, numeric |
| Time series | entities | time buckets | dense in recent time, sparse in old |

A cell is `(entity, key) → value`, with the key typed:
`attr:<name>`, `path:<json.path>`, `edge:<type>:<entity>`, `dim:<i>`,
`time:<bucket>`. Every key gets a column id; every entity gets a row id. The
**diagonal places all of them with the same rule**:
`lane = (row_id + column_id) mod N` (or a band of width `k`).

This sits **between relational and non-relational**:

- like a relational database, every value has a typed, queryable address,
  and columns can be scanned and aggregated;
- like a document or graph database, there is no fixed schema: a new JSON
  path or a new edge simply creates a new column;
- frequent keys behave like real columns (dense, compressed segments);
  rare keys stay sparse inside the same lanes ("fluid schema").

![The Entity Matrix: documents on the diagonal, relationships off it](img/entity-matrix.svg)

When rows and columns are both entities, the picture is simple: the cell
`(e, e)` on the diagonal is the entity itself (its fields, documents and
embedding: its JSON), and every cell `(a, b)` off the diagonal is a
relationship `a → b`. A row read returns an entity and everything it points
to; a column read returns everything that points to it.

### The model rotation

The project's author sketched the same idea from the other side: put the
four data models in a row, `S` (structured, relational), `JSON`, `GR`
(graph) and `K-V` (key-value), and shift that row one step for every
entity, so that `S` falls on the diagonal:

![Polyglot persistence against the model-rotated diagonal](img/model-rotation.svg)

This names exactly what is wrong with today's stack. **Polyglot persistence
(PostgreSQL + MongoDB + Neo4j + Redis) is the column-per-lane layout of
Phase 0, applied to data models**: each model lives on its own system, so a
burst of one kind of work (graph traversals after a product launch,
key-value lookups from many agents) lands on one system while the others
idle. Phase 0 measured that layout at 8× lane imbalance on a hot column.
Rotating the models down the diagonal is the fix Phase 0 proved for tables:
every lane holds every model, every entity's parts are spread over several
lanes, and a burst of any one model uses all lanes.

Formally, with `M` models and `N` lanes, the part of entity `r` in model `m`
goes to lane group `(r + m) mod M`; inside the group, the key decides the
lane. The engine (Phase 1a) already mixes all key kinds in every lane,
because column ids of every kind go through the same diagonal rule. Phase 1b
adds key-value keys as a fourth kind and makes the rotation exact, so every
model's load is spread by construction rather than by the luck of id
assignment.

## 3. Why the diagonal fits this model unusually well

Every shape above is read in **two directions**:

| Shape | Row read ("everything about X") | Column read ("X across everyone") |
|---|---|---|
| Relational | one customer record | `avg(balance)` |
| Document | one whole document | every document's `status` field |
| Graph | out-edges: whom does X follow | in-edges: who follows X |
| Vector | one entity's embedding | dimension statistics, quantisation |
| Time series | one entity's history | everyone's usage today |

Row stores serve the first column; column stores serve the second. The
diagonal is the one layout that spreads **both** evenly over every lane
(Phases 0–0e). That matters most for graphs: a popular vertex (a celebrity,
a big customer, a central concept in a knowledge graph) is a hot row **and**
a hot column at the same time. Phase 0g measures exactly that.

```mermaid
flowchart TB
    subgraph E["Entity Matrix tile on one lane"]
        direction LR
        CSC["Column segments<br/>(dense or sparse, compressed)<br/>→ fast column reads"]
        CSR["Row index<br/>(row id → cells on this lane)<br/>→ fast row reads"]
    end
    Q1["Row read: entity 42"] -->|"asks every lane<br/>its part of row 42"| CSR
    Q2["Column read: key edge:follows:42"] -->|"asks every lane<br/>its segment"| CSC
```

## 4. One query across all shapes

Because everything is one matrix, a cross-model question is one plan inside
one engine, in one transaction, on one consistent snapshot. In matrix terms,
joins and graph hops are sparse matrix products (the GraphBLAS idea), and
filters are column reads.

```sql
-- "Customers similar to #42, two hops from partner #7, whose open ticket
--  mentions refunds, ranked by usage this week"
SELECT c.id, c.name, sum(c.usage[time >= now() - 7d]) AS usage_7d
FROM   entities AS c
WHERE  c.type = 'customer'
  AND  similar(c.embedding, entity(42).embedding) > 0.8        -- vector
  AND  reachable(entity(7), c, via => 'referred', hops <= 2)   -- graph
  AND  c.ticket.status = 'open'                                 -- document
  AND  c.ticket.text MATCHES 'refund'
ORDER  BY usage_7d DESC                                         -- time series
LIMIT  20;
```

An agent gets this through MCP as one tool, and the same entity row also
comes back whole in one fan-out read: facts, documents, edges, embedding and
recent history of customer #42 together.

## 5. First evidence: power-law graphs (Phase 0g)

A graph with 65,536 vertices and 1,048,576 edges, sources and destinations
both drawn from a Zipf 1.0 law (a few vertices own a large share of edges,
as in social and knowledge graphs). 16 lanes, 32 clients; queries pick
vertices with the same popularity law. Five layouts:

| Layout | Edge `u → v` stored on lane | A row touches | A column touches |
|---|---|---|---|
| by source (most graph DBs) | `u mod 16` | 1 lane | 16 lanes |
| by destination | `v mod 16` | 16 lanes | 1 lane |
| 2D grid (known technique) | `(u mod 4)·4 + v mod 4` | 4 lanes | 4 lanes |
| banded diagonal, k=4 | `(u + (v mod 4)·4) mod 16` | 4 lanes | 16 lanes |
| diagonal | `(u + v) mod 16` | 16 lanes | 16 lanes |

### In memory (lane = CPU core): the work is the edges themselves

| Layout | Storage skew | Out-edges of popular vertices | In-edges of popular vertices | 50/50, popular | 50/50, uniform |
|---|---|---|---|---|---|
| by source | 2.12× | 161.2k/s · p99 1.75ms · 9.28× | 533.1k/s · p99 108.9µs | 249.0k/s · p99 514.9µs | 7.37M/s |
| by destination | 2.13× | 537.5k/s · p99 106.2µs | 157.9k/s · p99 1.76ms · 9.42× | 247.1k/s · p99 536.1µs | 7.58M/s |
| 2D grid | 1.43× | 470.0k/s · p99 330.0µs · 2.77× | 463.7k/s · p99 338.0µs | 469.9k/s · p99 311.0µs | **10.46M/s** |
| banded k=4 | 1.25× | 476.3k/s · p99 328.7µs | 635.5k/s · p99 100.6µs | 546.2k/s · p99 176.3µs | 7.88M/s |
| **diagonal** | **1.09×** | **655.2k/s · p99 95.2µs · 1.37×** | **648.9k/s · p99 100.0µs** | **654.9k/s · p99 96.1µs** | 6.49M/s |

```mermaid
xychart-beta
    title "Popular vertices, 50/50 out and in: throughput (k ops/s, in memory)"
    x-axis ["by source", "by destination", "2D grid", "banded k=4", "diagonal"]
    y-axis "k ops/s" 0 --> 700
    bar [249, 247, 470, 546, 655]
```

```mermaid
xychart-beta
    title "Popular vertices, 50/50 out and in: p99 latency (µs, in memory)"
    x-axis ["by source", "by destination", "2D grid", "banded k=4", "diagonal"]
    y-axis "p99 µs" 0 --> 600
    bar [515, 536, 311, 176, 96]
```

### Cluster nodes (100 µs per request): the work is the requests

| Layout | Out-edges, popular | In-edges, popular | 50/50, popular | 50/50, uniform |
|---|---|---|---|---|
| by source | 13.4k/s · p99 19.87ms · 5.95× | 9.7k/s · p99 4.10ms | 11.3k/s · p99 8.09ms | 43.0k/s |
| 2D grid | **20.8k/s** · p99 5.98ms | **20.6k/s** · p99 6.12ms | **20.8k/s** · p99 5.69ms | **61.1k/s** |
| diagonal | 10.7k/s · **p99 3.95ms · 1.05×** | 10.7k/s · **p99 3.98ms** | 10.7k/s · **p99 3.95ms** | 37.8k/s |

### What it says

1. **In memory, the diagonal is the best graph layout for popular
   vertices**, in both directions at once: 2.6× the throughput of storing
   edges by source on a mixed out/in workload, 39% more than the 2D grid,
   and 5–18× lower p99. The hottest vertex's edges are read by all 16 cores
   in parallel instead of one.
2. **Storage stays balanced.** Storing by source puts 2.12× the average
   number of edges on the fullest lane (the hub's lane); the 2D grid 1.43×;
   the diagonal 1.09×. With power-law data, a by-source cluster has to be
   sized for its hottest node.
3. **The fan-out trade-off from Phase 0 applies to graphs too.** When every
   request is expensive (cluster nodes) or vertices are mostly small
   (uniform queries), the 2D grid, which asks 4 lanes instead of 16, gives
   more throughput; the diagonal still gives the best p99 and balance. The
   2D grid is simply another fan-out setting (4 lanes per slice) of the
   same dial: 1 lane (by source), 4 (grid), 16 (diagonal).

So the band width `k` is the same dial for graphs as for tables, and the
engine can choose it per edge type: `k = lanes` for edge types with
celebrity vertices queried in memory, a grid-like `k = √lanes` for many
small neighbourhoods across a cluster.

## 6. Why this could be unique

| Existing approach | What it does | What the Entity Matrix adds |
|---|---|---|
| Multi-model databases (ArangoDB, SurrealDB, Couchbase) | One API, but each model stored in its own engine | One physical representation for every model, so cross-model queries need no translation and share one snapshot |
| GraphBLAS / FalkorDB | Sparse matrices for graphs | The same matrix also holds tables, documents, vectors and time series |
| ClickHouse JSON, Snowflake VARIANT | Dynamic sub-columns for JSON in a column store | The same, plus graph edges and row reads that are as cheap as column reads |
| 2D graph partitioning (GraphX, PowerLyra) | Balances edges in distributed graph processing | Uses the same placement for every data shape, with a tunable fan-out and parity |
| Vector databases | Similarity search on embeddings | Embeddings live next to the facts, edges and documents they describe, in the same row |

As far as we know, no system stores all five shapes in **one sparse matrix
with one placement rule** that balances rows and columns, survives failures
with parity, and lets an agent read an entity whole or scan a key across all
entities at the same cost. That combination is DiagonalDB's claim.

## 7. Benefits for the use case

- **One system instead of five** for agent memory, RAG, recommendation,
  fraud detection and customer 360: no pipelines and no drift.
- **"Everything about X" in one read**: all shapes of an entity come back
  from one fan-out, consistent at one snapshot.
- **Hubs do not melt a node**: popular entities and keys are spread over
  every lane by construction, in both directions.
- **Schema grows with the agent**: a new JSON field or a new relationship
  type is a new column, with no migration.
- **Analytics on the same data**: column reads over any key, including
  edge types and embedding dimensions, at column-store speed.
- **Cheap, graceful fault tolerance**: column parity at 1.5× storage
  (Phase 0e), with point reads that do not slow down when a node fails on
  the pure diagonal.

## 8. Open questions

- **Column ids for millions of keys.** Graph columns are other entities, so
  the key space is as large as the entity space. Sparse segments (compressed
  sparse column) per lane, and hashing keys to column ids, need measuring.
- **Row reads of wide entities.** An entity with a 1536-dimension embedding
  and thousands of edges is a very wide row. Reading only the key types a
  query needs (projection) must stay cheap.
- **Graph traversals.** Multi-hop queries are repeated sparse matrix
  products; the diagonal's balance should help, but traversal latency per
  hop is not measured yet.
- **Vector search.** Similarity search needs an index (graph-based or
  quantised); it can itself be stored as edges (`edge:near:<entity>`) in the
  same matrix. Not designed yet.
- **Query language.** SQL with graph and vector extensions (as sketched in
  section 4), or a smaller language designed for agents and MCP.

## 9. Next steps

1. **Phase 1a (done):** the storage engine with the Entity Matrix as its
   data model: fields, JSON documents and edges in one store, WAL, sealed
   diagonal tiles, compaction, recovery. See [phase1-engine.md](phase1-engine.md).
2. **Phase 1b:** one executor thread per lane, key-value keys and the exact
   model rotation, and an MCP server so an agent can use the store.
3. **Phase 1c:** the same agent-memory workload on PostgreSQL, the decisive
   comparison.
4. **Later:** documents with a fluid schema (frequent JSON paths promoted to
   dense columns), vectors, column parity on real disks.

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- graph
```
