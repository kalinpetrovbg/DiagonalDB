# Phase 1c: DiagonalDB against PostgreSQL

*Date: 2026-12-09 · Code: [`crates/diagonal-bench/src/pgcompare.rs`](../crates/diagonal-bench/src/pgcompare.rs)*

The Entity Matrix had a stop criterion. It must clearly beat PostgreSQL on
**2 of 4**:
1. speed;
2. hot entities;
3. analytics;
4. cross-model simplicity.

Phase 1c measures this on the agent-memory workload of Phase 1b, with the
same records and the same questions in both databases.

**Verdict:** the criterion is met on this workload. DiagonalDB clearly
wins on **analytics** and on **cross-model simplicity**, and on **speed**
with one caveat (see below). **Hot entities** were measured in Phase 1d
([phase1d-concurrency.md](phase1d-concurrency.md)): met as well.

## Setup

| | DiagonalDB | PostgreSQL |
|---|---|---|
| Version | `diagonal-store`, `shapes w=1`, 16 lanes | 17.12 + pgvector 1.0.0 (Docker image `pgvector/pgvector:pg17`) |
| Data model | one store, one transaction per 1000 customers | three tables: `customers` (columns + 2 × JSONB + `vector(32)`), `edges`, `usage`; primary keys plus indexes on `edges(dst, label)` and `usage(day)`, all created before loading |
| Loading | `Tx` per 1000 customers, then seal and compaction | `COPY` into the three tables per 1000 customers, then `ANALYZE` |
| Access | embedded, in process | client over a unix socket (the `postgres` crate), prepared statements |
| Durability | `fsync` off | `fsync`, `synchronous_commit` and `full_page_writes` off; `shared_buffers` 1 GB |
| Machine | Docker Desktop, 4 CPUs, same laptop | same |

The data set:
- 100,000 customers, each with 4 table fields, two JSON documents, about
  8 `bought` edges (Zipf 1.0 over 5,000 products), sometimes a `referred`
  edge, a 32-dimension embedding and 7 days of usage;
- 3.08 million DiagonalDB cells.

The two databases return the same answers:
- equal buyer counts (60,650);
- the same exact top-10 nearest neighbours (10/10).

## Results

Mean of two full runs. The runs differed by up to 10%, except DiagonalDB's
4-thread entity reads, which ranged from 78k to 116k/s.

| Question | DiagonalDB | PostgreSQL | Lead |
|---|---|---|---|
| Load everything | 5.7 s | 19.6 s | 3.4× DiagonalDB |
| Disk | 30 MB | 285 MB | 9.6× smaller |
| Whole entity as JSON, 1 thread | 22.6k/s | 4.7k/s | 4.8× DiagonalDB |
| Whole entity as JSON, p99 | 76 µs | 359 µs | 4.7× DiagonalDB |
| Whole entity as JSON, 4 threads | 97k/s | 18.5k/s | 5.3× DiagonalDB |
| **Whole entity, Postgres server side only** | 22.6k/s | 13.1k/s | **1.7× DiagonalDB** |
| One field of one entity | 1.17M/s | 6.6k/s | (round trip; see below) |
| **One field, Postgres server side only** | 1.17M/s | 83.5k/s | **14× DiagonalDB** |
| Who bought the top product (60,650 buyers) | 16.0 ms | 32.5 ms | 2.0× DiagonalDB |
| Sum of balance over all customers | 0.99 ms | 15.5 ms | **16× DiagonalDB** |
| Sum of one day of usage | 0.92 ms | 19.5 ms | **21× DiagonalDB** |
| 10 nearest embeddings, exact | 3.9 ms | 22.3 ms | 5.7× DiagonalDB |
| 10 nearest embeddings, Postgres with HNSW index | 3.9 ms (exact) | 0.90 ms (recall 8/10, index built in 22 s) | 4.4× Postgres |
| One field of every entity (`plan`, 100k values) | 40 ms | 45 ms | even |

```mermaid
xychart-beta
    title "DiagonalDB lead over PostgreSQL (x times faster, fair comparisons only)"
    x-axis ["entity (server side)", "field (server side)", "in-edges", "sum balance", "sum one day", "nearest exact", "plan column", "load"]
    y-axis "x faster" 0 --> 22
    bar [1.7, 14, 2.0, 16, 21, 5.7, 1.1, 3.4]
```

## Reading the results

### Speed: a win, with a caveat

DiagonalDB is embedded and Postgres is a server. Each Postgres query pays
one client-server round trip. On this machine a bare `SELECT 1` runs at
8,000 per second, which is about 125 µs. That round trip alone accounts
for most of the 170× gap on single-field reads.

The fair comparison is with that cost removed. The same lookups ran inside
Postgres, in a PL/pgSQL loop with no round trip:

| Read | DiagonalDB | Postgres, server side only | Lead |
|---|---|---|---|
| A whole entity | 22.6k/s | 13.1k/s | 1.7× DiagonalDB |
| One field | 1.17M/s | 83.5k/s | 14× DiagonalDB |

These are the numbers that count as a speed win. The client numbers in the
results table are what an application sees, but they mostly measure the
architecture rather than the storage.

Loading is 3.4× faster. Disk use is 9.6× smaller, for three reasons:
- each Postgres row carries a 24-byte header;
- every edge and usage row repeats the text id of its entity;
- Postgres needs B-tree indexes, while DiagonalDB stores cells in varint
  form and answers `in_edges` from the edge column itself, with no
  secondary index.

### Analytics: a clear win

Aggregates over one field of every entity are 16–21× faster. Postgres has
to read the whole heap of `customers` (wide rows with JSONB and vectors) or
the whole `usage` index range. DiagonalDB reads one column, in parallel
across 16 lanes. This is the column-store advantage, kept inside a store
that also serves whole entities.

Exact vector search is 5.7× faster for the same reason. With an
approximate HNSW index, Postgres is 4.4× faster than DiagonalDB's brute
force, at a recall of 8/10 and a 22-second index build. DiagonalDB has no
approximate vector index yet (see the next steps).

Returning one field of every entity with its id (100k pairs) ends even.
Both databases spend the time building 100k result values.

### Cross-model simplicity: a clear win

| | DiagonalDB | PostgreSQL |
|---|---|---|
| Schema | none | 1 extension, 3 tables, 2 extra indexes (9 lines of DDL) |
| Write a customer in all five shapes | 1 transaction with one call per cell group | 3 `COPY` streams (or 3 kinds of `INSERT`) in one transaction |
| Read everything about a customer | `db.row(id)` | one 12-line SQL query with 2 correlated subqueries and 4 JSON builders |
| Add a new kind of data (a second embedding, a new series) | write it | `ALTER TABLE` or a new table, a new index, and a changed read query |
| Vector search | built in (`nearest`) | the pgvector extension |

### Hot entities: measured in Phase 1d

The Phase 0 advantage under skew comes from lanes that are separate units
of work. Phase 0g measured, in memory:
- 655k vs 249k reads/s on popular graph vertices;
- 1.09× vs 2.12× storage skew.

The engine still ran all lanes in one process and had a single writer, so
a fair hot-entity test needed Phase 1d first: an executor per lane and
concurrent writers. Phase 1d built them and ran the test: DiagonalDB has no
skew penalty, PostgreSQL loses about 5× ([phase1d-concurrency.md](phase1d-concurrency.md)).

## Findings for the engine

1. **JSON output costs about three quarters of a whole-entity read.**
   - `row()` alone runs at about 92k/s (Phase 1b).
   - `row()` plus `to_json().to_string()` runs at about 22k/s.
   - Writing the JSON directly from the cells, without building the
     intermediate tree, is the next optimization.
2. **Heap locality matters after a heavy load.**
   - Right after loading, `in_edges` and `column` were 3–4× slower than
     after a reopen. The entity names were scattered across a heap full of
     freed memtable nodes.
   - Fix in this phase: the catalog now keeps all names in one contiguous
     buffer. This halved those reads (28 → 16 ms, 67 → 40 ms).
   - A store reopened from disk is faster still (8 ms and 26 ms). The rest
     of the gap is allocator behaviour when 60k small result strings are
     allocated.
   - The results table uses the slower state, without a reopen, because
     that is what a live server sees.

## Next steps

| Step | What |
|---|---|
| 1d | An executor per lane and concurrent writers; a hot-entity workload against Postgres (the fourth criterion) |
| 1e | Direct JSON output from cells; an approximate vector index per lane |

## Reproduce

```powershell
docker run -d --name diagonaldb-pg --cpus 4 --shm-size=1g -e POSTGRES_HOST_AUTH_METHOD=trust -v diagonaldb-pgsock:/var/run/postgresql pgvector/pgvector:pg17 -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c shared_buffers=1GB -c max_wal_size=4GB -c work_mem=64MB -c max_parallel_workers_per_gather=4
```

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -v diagonaldb-pgsock:/var/run/postgresql -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench --features postgres -- postgres
```
