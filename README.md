<div align="center">

<img src="diagonalDB-logo.svg" width="160" alt="DiagonalDB Logo"/>

# DiagonalDB

## Beyond Rows. Beyond Columns.

### The database for the age of artificial intelligence.

**Building the world's most advanced AI agent-first database.**

![Rust](https://img.shields.io/badge/RUST-000000?style=for-the-badge&logo=rust&logoColor=white)
![AI Native](https://img.shields.io/badge/AI--NATIVE-00D4AA?style=for-the-badge)
![Agent First](https://img.shields.io/badge/AGENT--FIRST-7B2FBE?style=for-the-badge)
![Diagonal Storage](https://img.shields.io/badge/DIAGONAL--STORAGE-0078D4?style=for-the-badge)

---

*Rethinking data. Redefining intelligence.*

<img src="docs/img/principle.svg" width="100%" alt="Store diagonally, read by row or by column"/>

**Store diagonally. Read by row or by column. Get the whole answer either way.**

</div>

## Built for AI agents

DiagonalDB is an embedded Rust database for AI agents that work with shared memory and task state. Agents are the intended clients for virtually all routine reads and writes. People configure the integration and oversee its use.

Agents connect through the `diagonaldb-mcp` server over stdio. The `row` tool reads an entity's fields, documents, outgoing relationships, embeddings, and history. Agents can look up incoming relationships with `in_edges`, find similar embeddings with `nearest`, and apply a batch of changes in one transaction with `write`. Row reads and scans each see a consistent snapshot.

## The Entity Matrix

Structured fields, JSON documents, graph edges, embeddings, and time series share one sparse matrix of cells addressed by `(entity, key)`. This lets an agent read different kinds of data about the same entity from one store. See [the Entity Matrix design](docs/matrix-model.md).

Each store chooses a placement. In the pure diagonal layout, a cell goes to lane `(row_id + column_id) % lanes`. The engine also supports placement by row, a banded diagonal, and rotation by data shape. See [the storage design](docs/diagonal-storage.md).

![Which lane each cell goes to in four layouts](docs/img/layouts.svg)

## Research direction

An agent preparing a quote may need a customer's credit limit, a product's stock level, and a carrier's delivery estimate. We want to test whether the engine can place cells that agents routinely read together on a common diagonal. When those cells fit on one lane, the engine can gather the inputs with a single lane request.

We also want to test recording the versions of those inputs with a proposed action. When the agent submits the draft, a conditional write would check those versions as part of the commit and report any changed inputs so the agent can refresh its decision.

## Development Status

🚧 Currently in research and early development.

- **Phase 0 (done):** prototype of the diagonal layout (cell `(r, c)` on lane `(r + c) % lanes`) against row and columnar layouts, with a lane simulator and a real thread-per-lane executor. Results and verdict: [docs/phase0-results.md](docs/phase0-results.md).
- **Phase 0b (done):** the banded diagonal, a tunable fan-out `k` from the sharded column store (`k = 1`) to the pure diagonal. `k` trades light-load latency against heavy-load throughput with scans unchanged. Results: [docs/phase0b-results.md](docs/phase0b-results.md).
- **Phase 0c (done):** drives that serve many reads at once. On modern NVMe the column store (`k = 1`) wins; fan-out pays off only on lanes with little parallelism of their own, where a middle band (`k = 4`) can beat both ends. Results: [docs/phase0c-results.md](docs/phase0c-results.md).
- **Phase 0d (done):** failover with parity in every row against 3 copies. Half the storage, gentler degradation and no hotspot after a failure, but degraded column scans collapse and rebuild is slower. Results: [docs/phase0d-results.md](docs/phase0d-results.md).
- **Phase 0e (done):** parity in the column direction too. Column parity (1.5× storage) fixes degraded scans; row + column parity (2.0×) degrades less than 3 copies; the pure diagonal with column parity keeps point reads unchanged when lanes die. Results: [docs/phase0e-results.md](docs/phase0e-results.md).
- **Phase 0f (done):** the write path: Raft-replicated WAL, memtable, tiles sealed with parity in one batch. Same write latency for every scheme; column parity sustains 33–68% more ingest than 3 copies (analytic). Results: [docs/phase0f-results.md](docs/phase0f-results.md).
- **Phase 0g (done):** graphs as an entity × entity matrix. In memory the diagonal is the best layout for power-law graphs: 2.6× the throughput of storing edges by source on popular vertices, 5–18× lower p99, and the most even storage. Results: [docs/matrix-model.md](docs/matrix-model.md#5-first-evidence-power-law-graphs-phase-0g).
- **Phase 1a (done):** the storage engine `diagonal-store`: fields, JSON documents and graph edges in one store, with a write-ahead log, sealed diagonal tiles, compaction and crash recovery. 500k cells/s ingest, 6 bytes per cell, ~10 µs to read a whole entity. Results: [docs/phase1-engine.md](docs/phase1-engine.md).
- **Phase 1b (done):** all five shapes (table, JSON, graph, vector, history) in one store, the shape rotation as a placement (a row read touches 5 lanes), `row` / `column` / `shape` / `nearest` reads, and `diagonaldb-mcp`, an MCP server that lets an AI agent use the store as its memory. Results: [docs/phase1b-shapes.md](docs/phase1b-shapes.md).
- **Phase 1c (done):** the same workload on PostgreSQL 17 + JSONB + pgvector. DiagonalDB is 16–21× faster on aggregates, 5.7× on exact vector search, 1.7× on whole-entity reads and 14× on single fields (against Postgres server side, without the network round trip), loads 3.4× faster and uses 9.6× less disk, with no schema. Results: [docs/phase1c-postgres.md](docs/phase1c-postgres.md).
- **Phase 1d (done):** a store shared by threads: a lock per lane, an executor thread per lane, group commit and three durability modes. On one hot entity DiagonalDB commits 1.1–1.3M writes/s and loses nothing to the skew; PostgreSQL drops about 5×, to 15–18k/s, once writers share a row (JSONB document) or a field (one row per field). Column scans got 2.6–3.8× faster. All four criteria of the stop rule are now met. Results: [docs/phase1d-concurrency.md](docs/phase1d-concurrency.md).
- **Phase 1e (done):** versioned cells and snapshot reads, seals that do not stop writers, direct JSON output. With readers on a hot entity, writers keep about 70% of their rate (13% in 1d), 19× PostgreSQL's writes and 3.3× its reads; whole-entity reads reach 46k/s, 9.7× PostgreSQL. None of these gains depends on the diagonal placement: on one machine it has the slowest row reads and no faster scans. Results: [docs/phase1e-mvcc.md](docs/phase1e-mvcc.md).
- **Phase 1f (done):** compared seven placements in a simulation calibrated with engine measurements. On the skewed workload with one simulated lane per core, the pure diagonal sustained 2.03× the throughput of row placement at the same row-read p99 target. Cell hashing reached 96% of the diagonal's throughput. In the simulated cluster, the diagonal reached 0.53× the throughput of row placement. Row placement, the banded diagonal, and the 2D grid had similar throughput there. See [the Phase 1f placement experiment](docs/phase1f-placement.md).
- **Phase 1g (next):** measure lane ownership by pinned threads in the running engine and check whether it reproduces the simulated gain.

## Try it with Claude Code

```powershell
docker build -t diagonaldb-mcp .
```

```powershell
claude mcp add diagonaldb -- docker run -i --rm -v diagonaldb-data:/data diagonaldb-mcp
```

## License

Proprietary Software. All rights reserved.

Copyright © 2026 Kalin Petrov.
