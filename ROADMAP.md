# DiagonalDB roadmap

**Which exchanges need attention, and what did each side report?**
DiagonalDB answers this in one query for
[one current report per side](README.md#why-the-diagonal-matters). The next
goal is to answer the same question across repeated deliveries, late
reports and corrections while the database maintains the list of differences.

**[Step 9](#9-act-on-the-measurements) comes next.** Test whether sharing
each log synchronization across more records helps concurrent writers
without delaying a lone writer. Work on the
[delivery examples and expected answers](#phase-2-two-sided-reconciliation)
can start now.

| Phase | Steps | Status | What we want to learn |
|---|---|---|---|
| [1. Performance and reliability](#phase-1-performance-and-reliability) | 1–11 | 1–8 complete, 9 next, 10–11 planned | How much traffic can one machine handle, and what survives a crash? |
| [2. Two-sided reconciliation](#phase-2-two-sided-reconciliation) | 12–16 | Planned | When does a computed diagonal save work for a real application? |
| [3. A public release](#phase-3-a-public-release) | 17–22 | Proposed for v1.0 | Can a team deploy and use DiagonalDB from its own application? |
| [4. Distributed storage](#phase-4-distributed-storage) | 23–26 | Longer term | Can we preserve the same answers across nodes and failures? |

The sequence can change as we learn. When a step closes, link its evidence
here and record the decision, including any reason to change course.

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

Start by repeating the ordinary `Sync` workload on representative storage.
The [control p99](docs/sync-commits.md#cost-of-profiling) varied widely on
the virtual disk. The first candidate is larger groups under contention.

| Finding from step 8 | What to try |
|---|---|
| Many small groups spend most of their time synchronizing | Test sharing a synchronization across more waiting writers. Measure the extra delay for a lone writer. |
| Writers spend most of their time waiting for a group | Trace lock ownership and wakeups. Test a shorter handoff between group writers. |
| Disk variability hides the effect, or no change helps consistently | Repeat on representative storage, publish the limits and keep the current implementation. |

Before tuning, set a target for p99 latency and an acceptable throughput
range for the workload. Compare the candidate and baseline on fresh,
matched runs with internal stage timers disabled. Keep a change only if
it meets those targets and passes the durability and correctness checks.
Preserve `Sync` as the default. A documented decision to stop tuning
closes step 9.

### 10. Stress recovery during concurrent edits

Extend the [existing recovery tests](docs/phase1-engine.md#verification)
by stopping a writer process during commits, seals and compaction. Track
acknowledged transactions outside that process. After each restart, verify
that recovery includes every acknowledged `Sync` transaction, applies
each batch atomically and reproduces both endpoints' counts and lists
from the recovered reports. Document the failure points tested.

### 11. Establish single-machine capacity

Scale from one million toward one billion stored reports. Separate live
reports from repeated updates to the same pair. At each size publish
memory, disk use, write throughput, p99 read and commit latency, and time
to reopen. Verify the results against an independent model. Report the
largest verified dataset, the hardware and the first limiting resource.

## Phase 2. Two-sided reconciliation

**London and Paris both report 200 cases for the day. Which deliveries
need attention?** Daily totals can hide two errors that cancel out.

| Delivery | London reports sending | Paris reports receiving | Paris minus London |
|---|---:|---:|---|
| A | 120 | 118 | −2 cases |
| B | 80 | 82 | +2 cases |
| **Daily total** | **200** | **200** | **Totals agree** |

The [current matrix](docs/paired-matrix.md#invariant) counts distinct
partners with differing reports. The proposed delivery view must identify
both shipments while making clear that Paris has only one affected partner.

### 12. Keep pair history across deliveries and periods

Give each exchange a shared identifier and distinguish the reporting
period from the time a correction arrived. Replay the example above.
When Paris corrects A to 120, only B should remain open. After Paris
corrects B to 80, both partners should see zero discrepancies. A query
for the original state must still show both differences after compaction
and restart.

### 13. Detect discrepancies in real time

Build on the counts already updated at commit time. Identify when a
discrepancy opens, changes or clears. Test missing reports, late arrivals,
duplicates and corrections. A repeated identical report must leave the
state unchanged. After each batch, compare both sides with an independent
replay. A transfer missing from both sides requires an expected schedule.

### 14. Subscribe to diagonal changes

Let an application follow one site's discrepancies from a known snapshot.
Disconnect a Paris subscriber, correct A, then reconnect. The subscriber
must recover the same open list as a fresh query. Document ordering,
duplicate handling and how to resume when history has expired.

### 15. Compare complete workflows with PostgreSQL and ClickHouse

Choose a workload and success criterion before the comparison. Replay
the same business scenario in all three systems. Start with the
[public electricity reports](docs/phase2-reconciliation.md#published-reports)
and label simulated late reports and corrections separately. Check answers
first. Publish the schemas, queries, indexes, client costs, durability and
visibility guarantees.
Measure time from a report arriving to an operator seeing the correct
list, along with write cost, storage and application code needed.

### 16. Establish where DiagonalDB earns its place

Evaluate the results against the criterion from step 15. For example, can
one query return the complete list within the operator's latency budget
without an application maintaining a second table of differences? Publish
a reproducible example, the trade-offs and the cases where another system
works better. If no meaningful advantage holds up, revisit the use case
before expanding the product.

## Phase 3. A public release

The current [Rust API](README.md#rust-api) and [MCP server](README.md#mcp-server)
are the starting point. The proposed v1.0 path adds a standalone service
and a workflow that a new user can run from a clean machine.

| Step | Deliverable | Acceptance check |
|---|---|---|
| 17 | Network server | Two authenticated clients submit opposite reports to one server. Each sees the same discrepancy from its own side, and the data survives a restart. |
| 18 | Query language | Document syntax for writing reports, inspecting a pair, listing differences and reading history. Run examples against the same expected answers as the Rust API. |
| 19 | Python and JavaScript drivers | Both clients run the warehouse scenario, distinguish missing values from explicit nulls and pass the same error and reconnect tests. |
| 20 | One-command Docker setup | Start the network service with one documented command, submit a report and verify it after recreating the container with its data volume. The existing [Docker image](Dockerfile) runs MCP over standard input. |
| 21 | Interactive web matrix | Select Paris on the diagonal, inspect both reports, correct a quantity and see both endpoint counts update. Verify the display against the API. |
| 22 | Public v1.0 release | Publish versioned artifacts, compatibility and upgrade guidance, backup and restore instructions and known limits. Rehearse installation, the full demo and recovery from backup on a clean machine. |

## Phase 4. Distributed storage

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

[Try the warehouse demo](README.md#try-it) · [Run the engineering checks](docs/first-steps.md#reproduce-the-engineering-checks)
