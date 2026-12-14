# DiagonalDB roadmap

**The AI Agents-First Database for Autonomous Coordination, State Reconciliation and Conflict Detection.**

[Documentation](docs/README.md) · [Run two agents](docs/agent-adapters.md#run-the-two-process-check) · [AgentBench evidence](docs/agentbench.md#live-delivery)

DiagonalDB records what one agent expects and what another reports.
The database maintains an actionable list for each participant, including
incompatible outcomes and missed deadlines. The [agent API](docs/agent-contracts.md)
builds on the same paired matrix as the [delivery workflow](docs/exchanges.md).

**[DiagonalDB 1.0.0](docs/installation.md) is a standalone local database with an agent API.**
The [first paced run](docs/agentbench.md#partial-ring-run) and the
[five-role rehearsal](docs/erp.md) inform this decision. The longer
comparison was stopped before the other implementations finished.
Version 1.0 focuses on local reconciliation, stable commands and
recoverable data. Performance leadership, live enterprise adoption
and distributed deployment remain unverified.

| Phase | Steps | Status | What we want to learn |
|---|---|---|---|
| [1. Performance and reliability](#phase-1-performance-and-reliability) | 1–11 | Initial measurements complete | How much traffic can one machine handle, and what survives a crash? |
| [2. Two-sided reconciliation](#phase-2-two-sided-reconciliation) | 12–16 | Complete for the first workflow | When does a computed diagonal save work for a real application? |
| [3. Client foundations and public release](#phase-3-a-public-release) | 17–22 | 17–22 complete locally | Can an agent application deploy and use DiagonalDB safely? |
| [3A. AI Agents-First reconciliation](#phase-3a-ai-agents-first-reconciliation-engine) | 20A–20H | 20A–20F local, 20G partial, 20H sandboxed | Does native reconciliation outperform or simplify equivalent agent workflows? |
| [4. Distributed storage](#phase-4-distributed-storage) | 23–26 | Gated on agent validation | Can we preserve the same answers across nodes and failures? |

The sequence can change as we learn. When a step closes, link its evidence
here and record the decision, including any reason to change course.

## Release plan after 1.0.0

These are development targets. The current public release remains 1.0.0.

| Target | Work | Evidence needed |
|---|---|---|
| 1.1 | [Resolution policies](docs/resolution.md), [Studio](docs/studio.md), Python and JavaScript packages, CLI, website and a model-backed example | Install from clean environments, complete a task, inspect a conflict and recover its history. Verify registry ownership and distribution terms before publishing packages. |
| 1.2 | Operations and remote access | Test TLS and access controls before enabling remote connections. Exercise scheduled backups, bounded history, metrics, power loss and continuous integration. |
| 1.3 | Evidence from real deployments | Run the 20H pilot and a matched 20G comparison. Publish latency, CPU, integration effort and measured model costs. |
| 2.0 | Distributed storage | Proceed to steps 23 through 26 only after the 20G and 20H decision. |

### 1.1 work list

- [x] Pin [six resolution methods](docs/resolution.md) at creation in the embedded engine. Verify both diagonals, vote eligibility, history and restart.
- [ ] Expose policies through a versioned server API and clients. Provision trusted templates per operation and tenant. Test that callers cannot weaken a required review.
- [ ] Show the initial method, pending participants, evidence references and decision in Studio. Let visitors compare the same 100 versus 98 dispute in the website simulation.
- [x] Run a five-agent sandbox in Studio and inspect changes at earlier revisions.
- [x] Build the [Python wheel](docs/client-packages.md) and test in a clean Linux environment.
- [x] Build the Node.js archive and [verify interoperability](drivers/check_packages.py) with the installed Python client.
- [ ] Publish verified packages to PyPI and npm under approved names.
- [x] Provide a [CLI](docs/client-packages.md#run-the-cli) for local contracts. Verified on Linux.
- [ ] Verify the generated Windows CLI launcher under the target application control policy.
- [x] Build the [product website](docs/index.html) with a browser-only matrix and three examples.
- [x] Verify the [live site](https://kalinpetrovbg.github.io/DiagonalDB/) and its assets against the Git tree.
- [ ] Measure a real model-backed handoff with synthetic inputs and no external side effects.

## Phase 1. Performance and reliability

### Completed experiments

| Step | Evidence | Outcome |
|---|---|---|
| 1 | [Replay real reports](docs/phase2-reconciliation.md#published-reports) | The independent model and the database agreed on 72 unresolved pairs across 340 electricity reports. |
| 2 | [Compare reads at one snapshot](docs/phase2-reconciliation.md#reading-both-axes) | `verify_diagonal()` checks the index and count against a scan at the same commit boundary. |
| 3 | [Evaluate automatic read selection](docs/paired-experiments.md#read-policy) | The candidate missed the dense workload target. Keep the index as the default and the scan available. |
| 4 | [Test physical placement](docs/paired-experiments.md#lane-placement) | The fastest layout varied with the access pattern and writer count. All layouts maintain the same logical diagonal. |
| 5 | [Compare indexed SQL](docs/paired-experiments.md#indexed-sql-comparisons) | SQLite, PostgreSQL and DiagonalDB returned the same ordered results. Client costs and durability settings differed. |
| 6 | [Measure concurrent writes](docs/commit-contention.md) | Bounded retries improved throughput in all 108 four-writer comparisons in `Write` mode. |
| 7 | [Limit available CPUs](docs/cpu-pressure.md#sync) | Cached writes improved under contention. In `Sync` mode the revised engine was faster in only 15 of 36 comparisons on the test VM. |

### 8. Explain slow synchronized commits

**Complete.** The [48 trials](docs/sync-commits.md) separated group waits,
writes and synchronization. With four writers each `sync_data` call
covered 2.32 records on average. A call was in progress during 99.59%
of the time spent in the slowest 1% of commits. All 24,576 profiled
commits waited for a synchronized prefix covering their own record.

### 9. Act on the measurements

**Complete. Keep the existing group commit policy.** The
[grouping experiment](docs/sync-groups.md) tested an extra 100 µs after
contention. The median throughput gain with four writers was 9.3%, below
the 15% target. Commit p99 improved in seven of twelve cases. Control
variation exceeded the apparent p99 gain. The experimental delay was
removed and `Sync` remains the default.

### 10. Stress recovery during concurrent edits

**Complete.** The [process recovery test](docs/process-recovery.md)
stops a writer at eight checkpoints during commits, seals and compaction.
All acknowledged batches survived. The reports, counts and differences
matched the independent model after reopening and again after a new
write and maintenance. Power loss remains a separate test.

### 11. Establish single-machine capacity

The [capacity study](docs/capacity.md) verified up to 40 million live
reports after reopening. The current row index and in-memory values
require at least 40 GB for a billion reports. Testing that scale remains
open pending a larger machine or a change to how the engine loads tiles.

## Phase 2. Two-sided reconciliation

**London and Paris both report 200 cases for the day. Which deliveries
need attention?** Daily totals can hide two errors that cancel out.

| Delivery | London reports sending | Paris reports receiving | Paris minus London |
|---|---:|---:|---|
| A | 120 | 118 | −2 cases |
| B | 80 | 82 | +2 cases |
| **Daily total** | **200** | **200** | **Totals agree** |

The [base matrix](docs/paired-matrix.md#invariant) counts distinct partners
with differing reports. The [exchange book](docs/exchanges.md) identifies
both shipments and shows that Paris has only one affected partner.

### 12. Keep pair history across deliveries and periods

**Complete.** The [delivery demo](crates/diagonal-store/examples/deliveries.rs)
distinguishes reporting period and delivery ID from arrival time. A
correction clears A while B stays open. After both corrections the
original revision still shows both differences across compaction and restart.

### 13. Detect discrepancies in real time

**Complete.** Each committed batch detects opened, changed and cleared
differences. Identical retries leave the revision unchanged. The
[exchange tests](crates/diagonal-store/tests/exchanges.rs) compare both
sites with an independent map after 96 batches.

### 14. Subscribe to diagonal changes

**Complete for embedded Rust.** A [subscription](docs/exchanges.md#follow-an-operators-list)
delivers missed revisions before live updates. Tests cover a disconnected
Paris reader, a restart and an overflowing queue. All revisions are retained.

### 15. Compare complete workflows with PostgreSQL and ClickHouse

**Complete.** The [workflow comparison](docs/operator-workflow.md)
fixed a 100 ms p99 target before measurement. All 4,608 lists matched.
DiagonalDB and PostgreSQL met the target. ClickHouse exceeded it with
synchronous single-report inserts.

### 16. Establish where DiagonalDB earns its place

**Complete for the tested workload.** All three systems answer in one
read. The [decision](docs/operator-workflow.md#when-the-diagonal-helps)
is to focus on clients that need the same discrepancy rules and revision
history. PostgreSQL remains a good choice for this workload. No general
speed advantage was established.

## Phase 3. A public release

The [local server](docs/server.md) joins the [embedded Rust API](README.md#rust-api)
and [MCP server](README.md#mcp-server). The 1.0 scope covers trusted local operation.
The interactive matrix uses the five-agent workflow in a temporary local database.

| Step | Deliverable | Acceptance check |
|---|---|---|
| 17 | Network server | **Complete for local TCP.** [Two authenticated clients](crates/diagonal-server/tests/network.rs) see the same open delivery across a process restart. The server checks site identity on every operation. |
| 18 | Query language | **Complete.** The [query examples](docs/server.md#example-with-two-connections) cover writes, pair inspection, lists and history. The tests compare the persisted snapshot with the embedded API. |
| 19 | Python and JavaScript drivers | **Complete for Python and Node.js.** [Both clients](docs/clients.md) run 31 shared steps covering the warehouse, nulls, missing values, reconnects and errors. |
| 20 | One-command Docker setup | **Complete.** [Compose](docs/clients.md#one-command-server) starts the service. After container recreation each client reads a historical delivery written by the other with the original keys. |
| 21 | Interactive web matrix | [Studio](docs/studio.md) shows both reports and the open count on each diagonal. [The integration check](drivers/check_studio.py) verifies corrections, historical reads, simultaneous edits and reset. The original warehouse UI example was adapted to agents. |
| 22 | Standalone local 1.0 | [Windows and Linux packages](docs/installation.md) verified with the five-role rehearsal, cold restore and agent adapters. The guide covers credentials, compatibility, retention and limits. Remote deployment remains out of scope. |

### Windows distribution after 1.0.0

The published 1.0.0 executables are unsigned. The [release script](docs/windows-signing.md)
supports certificate selection, timestamping and verification of both
extracted executables. The remaining check requires a publisher certificate.
Sign a new release candidate, download it on a separate Windows machine
and verify the signer, timestamp, launch and recovery example under the
target application control policy.

## Phase 3A. AI Agents-First reconciliation engine

The [agent book](docs/agent-contracts.md) reuses the paired invariant in
a separate directory. The numeric exchange book keeps its public semantics
and on-disk format. Its subscriptions remain embedded Rust only.

### 20A. Agent identity and registry (P0)

**Complete on loopback.** The [two-tenant test](crates/diagonal-server/tests/network.rs)
checks bound identities, roles, denied operations and a restart with a
rotated key. Credentials are provisioned locally.

Define stable, tenant-scoped agent identities independently of process
instances, authenticated reporter identity, contract ownership and
authorization. The current implementation runs on one machine.

**Acceptance:** two independently authenticated clients can register or
resolve identities and read only their authorized contracts. Reject
impersonation, cross-tenant access and unauthorized updates. Restart
without losing identities or authorization state.

### 20B. Agent-to-agent contracts (P0)

**Complete for exact-v1.** The [transition rules](docs/agent-contracts.md#transition-rules)
and [executable example](crates/diagonal-store/examples/agents.rs)
cover optional deadlines, corrections and durable retry receipts.

Model a contract with a tenant, unique task/contract ID, requester,
executor, expected typed outcome, reported outcome, deadline (optional),
and versioned deterministic comparison rule. Define allowed transitions,
idempotency keys and explicit pending, resolved, mismatched, overdue and
withdrawn states. Distinguish missing, unknown, null and failed. Keep the
base matrix's count of affected peers separate from the number of open
contracts. A contract may be valid even when it has no report yet.

**Acceptance:** the independent reference agrees with the agent book for
multiple contracts per pair, out-of-order and duplicate messages,
late acknowledgements, explicit corrections and deadline transitions.
Preserve existing delivery behavior and test compatibility.

### 20C. Native conflict detection (P0)

**Complete for the local model.** The [independent replay](crates/diagonal-store/tests/agents.rs)
compared 1,152 snapshots across sparse and dense traces. Every tested
list and affected-peer count matched. These are correctness results.

Atomically maintain the two statements, revision, per-agent unresolved
contract index and counts of affected peers and open contracts. Return
structured reasons and a stable contract ID in each discrepancy. Provide
a consistent-snapshot query and an independent recomputation verifier.
Deadline processing must use explicit, testable time semantics and must
not classify pending work as a contradiction.

**Acceptance:** compare every query and count against an independent
reference model over randomized concurrent traces, including sparse and
dense conflicts. No false positives or false negatives under the defined
rules. Corrections update both endpoints atomically.

### 20D. Real-time agent subscriptions (P0)

**Complete for the local server.** [WATCH](docs/agent-contracts.md#follow-one-agents-changes)
resumes from a scoped cursor. TCP tests cover duplicate delivery, server
and client restart, and authorization. The 64-event window test checks
the exact resynchronization boundary before and after maintenance.

Expose authorized, revisioned opened/changed/resolved/overdue notifications
over a machine-oriented interface. Define at-least-once delivery, cursor
scope, duplicate handling, bounded queues and replay or explicit
resynchronization after retention gaps. Do not claim exactly-once
external side effects.

**Acceptance:** disconnect and restart a consumer and server during
updates, then recover the same final state from a saved cursor or snapshot.
Verify no silent gaps, no cross-tenant events and bounded resource use
under slow consumers.

### 20E. Agent state history and recovery (P1)

**Complete for local process recovery with full retention.** The
[history study](docs/agent-history.md) covers access intervals, deadline
snapshots, storage growth and all eight process stops. Bounded history
and power-loss testing remain separate work.

Extend revision queries and persistence to contracts, authorization
changes and deadline transitions. Define history retention, snapshots,
compaction and upgrade compatibility; measure current state separately
from retained revisions.

**Acceptance:** verify all acknowledged Sync commits after process
termination at relevant checkpoints, historical views across maintenance
and restart, and documented retention boundaries. Test power-loss
guarantees separately before claiming them.

### 20F. A2A and MCP integration (P1)

**Complete for the [local adapters](docs/agent-adapters.md).** The two-process
test exercises MCP 2025-06-18 over stdio, Python and Node.js clients,
A2A 0.3.0 task imports, retries and missed changes. The adapter handles
a typed subset of A2A tasks. It supplies no remote A2A server.

Expose machine-readable contract operations and error schemas through
Python, Node.js and MCP, with a thin adapter for a pinned Agent2Agent
(A2A) protocol version. Map task identifiers and status transitions
without claiming that DiagonalDB replaces agent orchestration or that
MCP and A2A are interchangeable. Provide secure authentication and
transport guidance; do not expose the plaintext demo server publicly.

**Acceptance:** two independent agent processes delegate, report,
reconcile and recover after disconnect through the documented adapters.
Verify schema compatibility, authorization and idempotent retries.

### 20G. AgentBench (P0, decision gate)

**Partial, long comparison stopped.** The [comparison protocol](docs/agentbench.md)
defines the generators, independent reference, indexed PostgreSQL and
Redis implementations, a PostgreSQL scan control and the scoring rules.

| Check | Current evidence or next action |
|---|---|
| Correctness | [Three live traces](docs/agentbench.md#live-delivery) matched all 13,792 replies per implementation. The hub, ring and uniform graphs each used 100 simulated agents and 400 tasks. |
| Delivery and recovery | Each implementation matched 769 wakeups and 1,238 live recipient batches. The 12 process restarts preserved every acknowledged journal entry checked. Power loss remains untested. |
| Application code | The [pinned source count](docs/agentbench.md#source-count-results) is 144 lines for DiagonalDB, 226 for PostgreSQL and 202 for Redis. The 50% reduction target was missed against both alternatives. |
| Calibration | All 714,312 replies matched across nine 10,000-task runs. PostgreSQL completed the active portion fastest on all three graphs. The [raw intervals](docs/agentbench.md#calibration-for-the-first-comparisons) determine the common offered rates. |
| Paced comparison | DiagonalDB completed 100,000 tasks on the ring. The PostgreSQL run was cancelled, and the other controls did not start. No comparison qualifies for scoring. |
| Deferred work | The original plan below remains available for a future decision on scaling. No incomplete cell counts as a pass. |

| Dimension | Planned workload |
|---|---|
| Agent population | 100, 1,000, 10,000 logical agents |
| Interactions | 100,000; 1 million; 10 million |
| Conflict density | 0.1%, 1%, 10%, 50% |
| Faults | Duplicate, late and reordered submissions; 1%, 5%, 10% disconnected agents; process restart |
| Metrics | Write-to-visible and write-to-notification p50/p95/p99, conflict-query p99, throughput, CPU, peak RSS, disk, recovery time and application-specific reconciliation logic |

Use deterministic simulated agents for reproducibility. Measure real
agent runs separately in 20H. Include varied graph topology, multiple
contracts per pair, hot peers and repeated seeded trials. Count messages,
reconciliation code, LLM calls/tokens and cost only where actually
measured. Compare optimized event-driven alternatives, not only polling.

**Pre-registered target:** exact agreement with the oracle on every
check and zero lost acknowledged commits in tested process-crash
scenarios. Seek at least 2x lower conflict-query p99 or CPU per equivalent
workload against optimized alternatives at matched throughput and
guarantees, without unacceptable write/notification regressions.
Keep the original target of at least 50% less application-specific
reconciliation code for subsequent comparisons. Publish raw results,
limitations and negative findings. Apply the [published decision rule](docs/agentbench.md#decision-rule)
to matched runs. Record any protocol changes before new measurements.

If no meaningful, reproducible advantage emerges, narrow the use case
or revise the design before proceeding to distributed storage.

### 20H. Real-world multi-agent pilot (P0, decision gate)

**Local rehearsal complete. Live pilot open.** The [five-role workflow](docs/erp.md)
checks a failed invoice, a short stock issue and an overdue acknowledgement.
The original book and a restored copy diverge as expected after correction.
Indexed PostgreSQL passed the same business checks after restart. The two
client paths differ and their single-run timings cannot rank databases.

**Scope decision.** The source reduction missed its target and matched
performance is inconclusive. The standalone release focuses on local
applications that want a built-in typed contract, per-agent lists and
history. A live ERP pilot must still demonstrate operational benefit,
measure actual model usage separately and require human approval before
any irreversible or financial action. Distribution remains gated on that
evidence and a complete matched comparison.

## Phase 4. Distributed storage

Start after the 20G–20H decision gate confirms a compelling use case.

Keep the [paired invariant](docs/paired-matrix.md#invariant) across nodes.
Every supported snapshot must show consistent reports, index entries and
counts for both endpoints. Define the read and acknowledgement guarantees
before evaluating failure scenarios.

| Step | Deliverable | Acceptance check |
|---|---|---|
| 23 | Replication | Stop a replica during corrections. Once it catches up, compare its reports, counts and differences with the source at the same commit. |
| 24 | Sharding | Place endpoints on different nodes and move data under load. Verify each supported snapshot against a single-node replay, including pairs that cross shard boundaries. |
| 25 | High availability | Exercise node loss and network partitions. Verify that conflicting writers cannot both take ownership, check acknowledged writes against the published guarantees and measure failover time. |
| 26 | Automatic recovery | Replace a failed node, restore a snapshot and replay later changes automatically. Measure time to rejoin and verify the full paired state before returning the node to service. |

[Try two agents](README.md#the-agent-to-agent-use-case) · [Try the warehouse demo](README.md#try-it) · [Run the engineering checks](docs/first-steps.md#reproduce-the-engineering-checks)
