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

## Our Vision

Rethinking the foundations of data storage for a world driven by artificial intelligence, autonomous agents, and intelligent computing.

DiagonalDB is an ambitious database engine project written in Rust, exploring an entirely new approach to data architecture beyond traditional rows and columns.

**A new database paradigm for a new era of computing.**

Row stores keep rows together. Column stores keep columns together. DiagonalDB places every cell along the **diagonals** of a table, so rows and columns are both spread evenly over every core, disk or node. Read the full idea: [docs/diagonal-storage.md](docs/diagonal-storage.md).

![Which lane each cell goes to in four layouts](docs/img/layouts.svg)

**The Entity Matrix.** Tables, JSON documents, graph edges, embeddings and time series are all stored as cells `(entity, key) → value` of one sparse matrix and placed by the same diagonal rule. That puts an AI agent's facts, documents, relationships, vectors and history in one engine instead of five. See [docs/matrix-model.md](docs/matrix-model.md).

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
- **Phase 1f (done):** does the diagonal earn its place? A pre-registered simulation of independent lanes, with request costs measured in the engine, seven placements and a kill criterion. With shard-per-core lanes and skewed access, the diagonal reaches 2.03× placement by row and passes. The gain comes from spreading a hot entity: hashing by cell gets 96% of it. With lane requests above about 2 µs, or in a cluster, banded k=4 or placement by row is better, and the diagonal falls to 0.53×. Placement stays a per-store choice; the project stands on the cell model. Results: [docs/phase1f-placement.md](docs/phase1f-placement.md).
- **Phase 1g (next):** shard-per-core lanes in the real engine, to check whether the simulated gain of the diagonal is real.

```powershell
docker build -t diagonaldb-mcp .
```

```powershell
claude mcp add diagonaldb -- docker run -i --rm -v diagonaldb-data:/data diagonaldb-mcp
```

## License

Proprietary Software. All rights reserved.

Copyright © 2026 Kalin Petrov.
