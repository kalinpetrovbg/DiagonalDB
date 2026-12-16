# DiagonalDB Performance Roadmap

> Performance & Optimization Phase — initiated 2026-12-16.
> All targets below are hypotheses until supported by reproducible, matched measurements.

## Objective

Establish whether the native paired matrix, diagonal counters and sparse conflict indexes offer a measurable advantage for autonomous agent coordination. Optimize single-node performance before distributed storage. This roadmap supplements [ROADMAP.md](ROADMAP.md), especially decision gates 20G–20H; it does not supersede the frozen [AgentBench v1 protocol](docs/agentbench.md).

## Existing baseline

| Evidence | Status |
|---|---|
| AgentBench correctness, live delivery, process recovery | Verified on three small graphs; not a scored performance result |
| Calibration, 10,000 tasks per engine and topology | PostgreSQL fastest in all three single runs |
| 100,000-task matched comparison | Incomplete; no scored comparison |
| Native matrix capacity | 40 million live reports verified; 88,956 reports/s in 1,000-report Sync batches; 2,683 MiB peak RSS; 3.13 s warm-cache reopen |
| Application-specific code | 144 lines vs PostgreSQL 226 and Redis 202; 50% reduction target missed |

Sources: [AgentBench](docs/agentbench.md), [capacity](docs/capacity.md), [operator workflow](docs/operator-workflow.md), [paired experiments](docs/paired-experiments.md). Matrix reports are not agent tasks; batch ingestion is not single-transaction throughput.

## Execution plan

| ID | Priority | Deliverable | Acceptance |
|---|---|---|---|
| P01 | P0 | Reproducible baseline and CI smoke | Release build, tests, native engine and capacity smoke; retain raw logs and machine metadata |
| P02 | P0 | Standard engine benchmarks | Single insert, bulk insert, random point read/update, mixed and concurrent reads/writes; separate Sync and non-Sync; p50/p95/p99 and throughput |
| P03 | P0 | Finish AgentBench 20G | Complete nine initial matched cells, all three topologies and seeds; preserve original scoring rules |
| P04 | P0 | Diagonal Advantage | Count and full conflict-list reads, paired update/resolution, notification delivery; compare against optimized indexed PostgreSQL and Redis |
| P05 | P0 | Profiling | Attribute CPU, allocation, lock contention, journal serialization, fsync and notification costs before changing the engine |
| P06 | P0 | Optimize and retest | Change one bottleneck at a time; correctness, recovery and matched before/after evidence |
| P07 | P1 | Scale and resource efficiency | 100/1,000/10,000 agents; 100k/1M/10M tasks; peak memory, disk, CPU/task, cold and warm startup; report resource limits |
| P08 | P1 | Historical reads and recovery | Historical snapshots, replay, retention/compaction, crash recovery; distinguish process crash from power loss |
| P09 | P1 | Regression automation | Fast PR smoke, manual controlled performance runs; shared hosted-runner timings are diagnostic, not release claims |
| P10 | P1 | Public Benchmarks page | Versioned plots, hardware, software, parameters, raw samples, scripts and negative results |

## Workload matrix

- Standard workloads: uniform and skewed point reads, updates, single and batch writes (1/100/1,000), mixed 95:5 and 50:50, 1/2/4/8/16 clients.
- Agent workloads: ring, uniform and hub; 0.1%, 1%, 10%, 50% final conflict density; offline consumers 1%, 5%, 10%; duplicate, late and reordered submissions.
- Start with the existing 100-agent/100,000-task protocol, 10% conflicts, 5% offline, seeds 41/73/107. Recalibrate on a new controlled machine under a versioned protocol before scoring there; the current full runner rejects a different calibration environment.
- Diagonal Advantage: isolate native count lookup, full list with result size recorded, and update-to-visible/update-to-notification. Compare at matched offered load and equivalent state, history, indexes and acknowledgement guarantees. Include sparse and dense cases and concurrent hot peers.
- Primary competitors: PostgreSQL (indexed and maintained projections), Redis (durable AOF and equivalent logic). SQLite for embedded-only comparisons; Neo4j, ClickHouse and SurrealDB only where semantics and workload justify inclusion.

## Measurement rules

Record commit, release mode, CPU, RAM, OS, storage, filesystem, database versions/image digests, seeds, durability, client path, concurrency, dataset size, warmup and timed sample counts. Run engines serially on the same host with fresh datasets and rotate engine order. At least three independent trials per scored cell. Report each trial, median paired ratios, p50/p95/p99 and raw samples. Use at least 1,000 observations for scored p99; distinguish batching and end-to-end task throughput. Record client and server CPU, RSS, allocated disk and result cardinality. Separate correctness, recovery, smoke and performance results. Do not infer LLM token savings from synthetic clients.

## Decision gates

- Mandatory: every checked response matches an independent reference; no lost acknowledged commits in tested process-crash scenarios; no authorization or consistency regressions.
- Seek at least 2x lower conflict-query p99 or CPU per task at equivalent throughput and guarantees, consistent with the existing AgentBench gate.
- Stretch hypotheses: 2–10x lower conflict-query latency, 2x lower memory, 50% less custom reconciliation code. Not release claims.
- Publish regressions, unmatched load, failures and negative results. If no meaningful advantage survives optimized baselines, revise the design or narrow the use case before distribution.

## Initial run commands

From a clean checkout with stable Rust, Python 3.14 and Docker where required:

```sh
cargo test --locked --workspace
cargo run --release --locked -p diagonal-bench -- engine --quick
cargo run --release --locked -p diagonal-bench -- capacity 1
python -B -m unittest discover -s crates/diagonal-bench/agentbench
python -B crates/diagonal-bench/agentbench/score.py target/performance-smoke --smoke
python -B crates/diagonal-bench/agentbench/score.py target/performance-smoke --verify
```

The smoke comparison is deliberately ineligible for scoring. Full AgentBench runs must follow the calibrated environment requirements in [AgentBench](docs/agentbench.md#paced-trials).

## Status tracker

- [x] P01 — collect and verify initial baseline artifacts (2026-12-16; [run 49757759783](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49757759783))
- [x] P02 — standard benchmark coverage and matched competitor diagnostic baselines (2026-12-16; controlled release claims remain open)
- [x] P03 — nine full-size matched AgentBench diagnostic cells completed; controlled release gate remains open
- [x] P04 — initial Diagonal Advantage diagnostics complete; controlled and concurrent tests remain open
- [ ] P05 — bottleneck profiling launched; verified evidence pending
- [ ] P06 — measured optimization results
- [ ] P07 — scale and efficiency results
- [ ] P08 — history and recovery results
- [ ] P09 — repeatable regression checks
- [ ] P10 — public benchmark page

Results are scoped to the documented workloads and environments. Hosted diagnostics are not controlled release claims.

## P01 execution evidence (2026-12-16)

[Successful workflow run](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49757759783) at commit `5491947b93826c7bafe38164eddd24e34b5ff47d`. Workspace tests passed. AgentBench smoke verified 4,371 replies and 198 live batches per engine across DiagonalDB, PostgreSQL, Redis and the scan control; raw samples were verified by the runner. The optional calibration was skipped. [Native evidence artifact](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49757759783/artifacts/16979786081) · [Agent evidence artifact](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49757759783/artifacts/16978702497).

Native scalar test: 10,000 customers, 40,000 cells, 16 lanes, four reader threads, Write durability (no fsync). Diagonal placement: 1.84M cells/s ingest, 3.63M point gets/s, 1.27M rows/s, 0.9 µs row p99. By-row placement: 1.59M cells/s ingest, 3.65M point gets/s, 2.10M rows/s, 0.6 µs row p99. These are native placements, not independent databases.

The Sync capacity test verified 1,000,000 live reports in 1.333 s load (approximately 750,110 reports/s, 1,000 reports per commit); batch p99 1.827 ms; single-correction commit p99 0.387 ms; diagonal read p99 9.247 µs; reopen 29.558 ms with warm OS cache; peak RSS 192,500 KiB. Source: native job log and artifact. Hosted-runner results are diagnostic, not comparable to the prior local baseline or proof of a performance advantage.

P02 begins with a standalone standard-workload diagnostic suite. P03 remains gated on a complete, controlled comparison; the historical full AgentBench runner requires matching calibration environment metadata. No smoke trial counts as a scored result.

## P02 execution evidence (2026-12-16)

[Native run 49758726236](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49758726236) completed all 150 workload summaries and verified their raw percentiles. [Comparative run 49762003377](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49762003377) completed 468 summaries (18 engine/mode/seed trials, 26 workloads each), checked expected values and recomputed raw percentiles. [Comparative artifact](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49762003377/artifacts/16981646015). The following are medians of the three per-engine trial throughputs, rounded to items/s; not paired-ratio scores.

| Sync workload | DiagonalDB | PostgreSQL | Redis |
|---|---:|---:|---:|
| Single insert | 7,075 | 11,379 | 7,549 |
| Bulk insert (1,000 items) | 1,022,399 | 247,080 | 733,483 |
| Uniform point read | 63,849 | 33,456 | 29,585 |
| Skewed point read | 36,087 | 21,264 | 29,528 |
| Random update | 8,114 | 10,563 | 8,550 |
| Mixed 50% writes, 16 clients | 25,352 | 17,853 | 30,598 |

Uniform point-read p99 medians: 25.763, 56.609, 48.618 µs respectively. Bulk p99 has only 20 samples per trial and is descriptive. All engines ran sequentially with two CPU and 2 GiB engine limits and a one-CPU client. The scalar DiagonalDB adapter is benchmark-only; the PostgreSQL baseline uses text SQL upsert rather than prepared statements or COPY; Redis uses SET/MSET. These client and protocol costs, small working sets and shared host variation limit generalization. Relaxed durability configurations are not identical power-loss guarantees. Concurrent workers own disjoint keys. P02 diagnostic coverage is complete; independent controlled comparison and optimized baseline variants remain necessary for any release claim. No agent-coordination speed advantage is inferred from this scalar test.

## P03 execution evidence (2026-12-16)

[Run 49762767067](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49762767067): all nine cells completed successfully and all nine passed the existing offered-rate match test. 100 agents, 100,000 tasks per engine, four implementations, three topologies, three seeds; 3.6 million task lifecycles across implementations. Each cell was calibrated independently on its own hosted runner. Targets ranged from 218 to 1,286 tasks/s. The original frozen calibration and scoring protocol remain unchanged; hosted diagnostic results are not release-score eligible.

| Median across nine cells | DiagonalDB | PostgreSQL | Redis |
|---|---:|---:|---:|
| CPU ms/task | 0.342 | 0.647 | 0.412 |
| Visibility p99 (ms) | 1.506 | 58.991 | 7.179 |
| Notification p99 (ms) | 0.501 | 1.309 | 0.745 |
| Full conflict query p99 (ms) | 1.013 | 0.765 | 0.710 |

Median within-cell competitor/DiagonalDB ratios: PostgreSQL CPU 2.203, visibility 11.720, notification 2.198, query 0.615; Redis CPU 1.254, visibility 1.603, notification 1.418, query 0.679. Full conflict reads remain a weakness. Differences in hosted hardware/load and benchmark client paths prevent general release claims. The controlled decision gate remains open.

## P04 diagnostic design (2026-12-16)

A separate benchmark-only adapter uses the existing AgentBook contract, history, receipt and bounded feed semantics, plus an authorized count-only read of the two native diagonal cells. PostgreSQL receives atomically maintained open-contract and distinct-peer counts, with its indexed conflict projection; Redis uses native ZCARD/HLEN. The frozen P03 scoring implementations are not modified. The new comparison does not imply a public count-only API.

First matrix: 100 agents, 10,000 contracts, hub-skewed endpoint distribution, 0.1/1/10/50% initial open conflicts, seeds 41/73/107. For each of three engines, measure 1,000 observations each for uniform/hot count and full list reads, and 1,000 hot-peer corrections/resolutions with actual visibility and two-endpoint notification observations. Target 100 operations/s; record result cardinality, raw samples, p50/p95/p99, dispatch lag, matched-rate decision and container resource counters. An independent reference verifies all checked replies and notification contents. No claim is made for concurrent hot writers, 100k/1M/10M contracts, per-phase server CPU, power loss or dedicated-host results in this initial diagnostic matrix; those remain separate work. The native count-only path is benchmark-feature gated, and no production server interface changes are introduced.

Workflow: [performance-advantage.yml](.github/workflows/performance-advantage.yml). Initial P04 results are documented below.

## P04 execution evidence (2026-12-16)

[Run 49789475407](https://github.com/kalinpetrovbg/DiagonalDB/actions/runs/49789475407): 12/12 cells completed, all seven phases in every cell passed the offered-rate match test. 252,000 measurements across three engines (seven metrics, 1,000 observations each, 12 cells). Medians of per-cell p99 latency in ms:

| Phase | DiagonalDB | PostgreSQL | Redis |
|---|---:|---:|---:|
| Uniform count | 0.158 | 0.476 | 0.404 |
| Hot count | 0.154 | 0.437 | 0.387 |
| Uniform list | 0.504 | 0.643 | 0.582 |
| Hot list | 1.082 | 0.841 | 1.333 |
| Hot commit | 1.142 | 1.216 | 1.289 |
| Hot visibility | 1.380 | 1.561 | 1.542 |
| Hot notification | 1.544 | 1.909 | 1.724 |

Hot count beat PostgreSQL in 12/12 cells (median paired ratio 2.101) and Redis in 11/12 (1.437). Uniform count paired ratios 1.922 and 1.836. Hot list at 50% initial conflict density had median p99 6.994 ms versus 2.485 ms PostgreSQL and 7.493 ms Redis. The dense-list bottleneck is the primary P05 investigation. These are diagnostic results, not proof of an architecture-only advantage: transport and client paths differ, and the host is shared. The initial benchmark does not include concurrent hot writers or larger datasets; controlled release gate remains open.

## P05 profiling design (2026-12-16)

[Workflow](.github/workflows/performance-profiling.yml) uses an optimized Rust build with debug symbols. Four fresh 10,000-contract fixtures have 100 agents and all contracts attached to one hot endpoint, with 0.1/1/10/50% open conflicts. This deliberately isolates worst-case cardinality; it is not the identical P04 hub distribution. Measure 1,000 count and full-list reads; separately clock index traversal, validation and contract cloning, count reads and response formatting. Verify each instrumented snapshot against the normal path and an independent scan. Allocation calls and requested bytes are collected in a separate pass (not net retained memory). Measure the adapter-style outer mutex with 1/4/8 reader threads, native correction/visibility/feed timings, paired-store WAL sync timing, and a separate syscall summary. Collect Callgrind instruction profiles with debug symbols; instruction counts are not native CPU-time measurements. No algorithm optimization in this stage. Native feed timing excludes network delivery; contention uses an embedded simulation, not production network throughput. WAL microbenchmark is not a full AgentBook commit breakdown. Hardware counters and per-function wall-clock attribution may require a dedicated host. P05 results pending.
