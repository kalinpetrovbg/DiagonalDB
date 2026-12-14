# AgentBench v1

[Documentation](README.md) · [Agent contracts](agent-contracts.md) · [Roadmap](../ROADMAP.md#20g-agentbench-p0-decision-gate)

[Step 20G](../ROADMAP.md#20g-agentbench-p0-decision-gate) asks how much
work a database can remove from agents that must agree on shared tasks.
The local comparison covers a single tenant and four implementations.
All four matched the [live traces](#live-delivery). DiagonalDB required
fewer [application-specific lines](#source-count-results) than either
indexed alternative. Both reductions fell short of the target. The
[calibration](#calibration-for-the-first-comparisons) sets the offered
rates. Matched latency and resource comparisons remain open.

[Reproduce the checks](#reproduce-the-untimed-checks) · [See the workload](#workload-and-answers) · [Review the decision rule](#decision-rule)

## Reproduce the untimed checks

Use a clean checkout, Python 3.14 and Docker with Linux containers. Run
from the repository root. The first command needs only Python.

```sh
python -B -m unittest discover -s crates/diagonal-bench/agentbench
python -B crates/diagonal-bench/agentbench/preflight.py
```

The [runner](../crates/diagonal-bench/agentbench/preflight.py) compiles
the Rust example from Git HEAD and reads the Python, SQL and Lua files
from the checkout. It starts one fresh, network-isolated container per
engine, capped at two CPUs and 2 GiB with swap disabled. No host paths,
published ports or existing databases are used. It kills only its own
container after reading an acknowledgement, restarts that same container
and removes it and its anonymous volumes on exit. Use `--engines redis`
for one implementation or `--topology ring` for another graph.

The default fixture has 100 agents, 400 tasks, 50% final conflicts,
10% offline subscribers, a hot hub and seed 41. The SHA-256 of all
group, command and expected reply triples, separated by tabs and LF,
is `2a1b91f183155b3c781dc1bf5ef835d0c8865f920c2cc1c0c55f80a061aafb0d`.
The digest includes the restart marker. The trace has 4,474 actual
requests. The first audit covers 514 committed revisions and the final
audit covers 936. Exactly one consumer must replace an expired cursor
with a full snapshot. This small test does not qualify as a scored run.

On the initial local run each of DiagonalDB, indexed PostgreSQL, Redis
and the PostgreSQL scan control matched every reply. All 514 acknowledged
revisions survived the forced restart of each container. The driver
verified 292 connected endpoint batches, including 232 openings, 21
changes, 20 resolutions and 19 overdue notifications per implementation.

## Workload and answers

The [generator](../crates/diagonal-bench/agentbench/workload.py) uses a
local Python random generator with a published seed. Each interaction is
one task lifecycle, including retries, corrections and reads. Many tasks
can share an agent pair. The [reference](../crates/diagonal-bench/agentbench/oracle.py)
keeps submitted facts and unlimited change histories. On a query it walks
the agent's assignments, compares types and values, sorts the open tasks
and counts distinct partners. It derives replay availability from the
complete recipient history independently of each engine's bounded feed.
No engine supplies any expected answer or subsequent command.

- Choose requesters uniformly. Executors are the next agent on a ring,
  a uniform different agent, or agent zero with 80% probability for
  nonzero requesters in the hub graph. The rest of the hub choices use
  the uniform rule.
- Draw the final conflict set without replacement. Exactly
  `floor(tasks * basis_points / 10000)` tasks end open. Temporary
  conflicts and overdue tasks also contribute to event traffic.
- Use [exact-v1](agent-contracts.md#transition-rules) with signed
  integers, codes, explicit null, unknown, failed and absent reports.
  A draw from 0 to 99 selects a delayed report for 0–3. The clock
  advances once before that report. At most one finite deadline is
  pending. Draws 4–8 produce an initial mismatch and a second edit.
  Draw 4 withdraws a task destined to close. Other second edits correct
  it or leave it open and also attempt a stale correction.
- Every 23rd task starting at zero attempts its report before creation.
  Every 17th replays the original report and tries to reuse its key for
  a different command. Rejected writes consume no revision or receipt.
- Check every accepted change with a point read. Follow every actionable
  transition at each connected endpoint. Query the worker's entire open
  list on every 100th task starting at zero. Compare every field, the
  ordered list, distinct peer count, revision and complete event batches.
- Disconnect the first 1%, 5% or 10% of logical subscribers after their
  initial snapshots. Their writers keep working. They resume after the
  last task. A gap beyond the 64-event window requires a new snapshot.
  This models an offline consumer, not a network partition.
- After half of the tasks, kill the engine process group. Check the
  ordered journal in chunks of 256, all agent snapshots, all original
  receipts and all current contracts, including closed tasks. Reconnect
  the active consumers. Repeat the audit at the end. Journal comparison
  precedes retries so a resend cannot hide a missing write.

## Implementations

The harness submits only canonical ASCII commands from this generator
in a single serial order. Each engine retains the full command history
and retry keys, records one revision per accepted mutation, and maintains
the same two recipient feeds. The adapters trust the harness with all
roles, including journal access. They are unsuitable for public access.
No comparison here tests authentication, concurrent writers, arbitrary
input, power loss or running out of disk.

| Engine | Write and read paths |
|---|---|
| [DiagonalDB](../crates/diagonal-bench/examples/agentbench.rs) | The embedded agent book synchronizes its journal and updates the paired indexes. The adapter calls the existing snapshot and change APIs. A benchmark-only journal reader is compiled with `bench-internals`. |
| [PostgreSQL 17](../crates/diagonal-bench/agentbench/postgres.sql) | A transaction updates tasks, receipts, the journal, ordered open rows, partner multiplicities and both feeds. The clock row serializes commits. Use `fsync=on` and `synchronous_commit=on`. |
| [Redis 7.4](../crates/diagonal-bench/agentbench/redis.lua) | One script updates hashes, sorted sets, the full command stream and two bounded recipient streams. Use AOF with `appendfsync always`, no automatic rewrite and no periodic RDB snapshots. Abort on any script or storage error. |
| PostgreSQL scan | The same function and durability, with membership indexes and conflict selection at query time. It keeps the durable feeds. Report this control separately. |

The first correctness driver uses local pipes, psql and redis-cli. It
directly checks replay batches at the expected points. Its wall time is
unsuitable for comparisons. The live client below checks the additional
step from commit to delivery.

## Live delivery

Run the same trace with actual subscriptions. Use one fresh engine and
one client container at a time. The client shares the engine's isolated
loopback network, has one CPU and 1 GiB of memory, and uses Python's
standard library. Run each command separately.

```sh
python -B crates/diagonal-bench/agentbench/live.py
python -B crates/diagonal-bench/agentbench/live.py --topology ring
python -B crates/diagonal-bench/agentbench/live.py --topology uniform
```

The [launcher](../crates/diagonal-bench/agentbench/live.py) runs a
[common client](../crates/diagonal-bench/agentbench/subscriber.py) with
three [persistent connections](../crates/diagonal-bench/agentbench/wire.py).
One issues writes and reads. A second receives the committed revision,
requester and executor through the DiagonalDB benchmark adapter,
PostgreSQL LISTEN/NOTIFY or Redis Pub/Sub. A listener thread uses the
third connection to read the durable change batch for each connected
recipient from its own saved cursor. The thread has no access to the
list of expected deliveries. The verifier compares the exact batches,
including the cursor used to request each one.

At the end of each phase a marker on the subscription connection orders
all pending notices before the final check. The complete wakeup stream
must match a digest computed from the reference, even if a notice has
no connected recipients. The launcher retains the client's actual
cursors across engine death, then starts a fresh client. All consumers
try to resume at those positions. Older gaps require a new snapshot.

This multiplexes one trusted tenant through one subscriber. The extra
loopback protocol and its journal access are for isolated test data only.
The regular authenticated agent service still exposes per-agent WATCH.
The benchmark permits no unauthenticated external connections. No
polling, simulated delays or oracle-triggered delivery enter this check.
These runs establish delivery semantics only.

All four implementations matched these local checks for seed 41. The
[run log](data/agentbench-live.txt) records the verified results at
[revision 93bc260](https://github.com/kalinpetrovbg/DiagonalDB/commit/93bc260865cd8b7f21464c885832e5f055662a3a).
Counts are per implementation, with 100 agents and 400 tasks in each
fresh database, 50% final conflicts and 10% disconnected subscribers.

| Graph | Replies | Wakeups | Live batches | Revisions before kill | Final revisions | New snapshots after a gap |
|---|---:|---:|---:|---:|---:|---:|
| Hub | 4,474 | 255 | 292 | 514 | 936 | 1 |
| Ring | 4,630 | 248 | 461 | 517 | 932 | 0 |
| Uniform | 4,688 | 266 | 485 | 520 | 941 | 0 |

Each wakeup can reach zero, one or two active recipients. All 12
process restarts preserved every acknowledged journal entry checked.
The host and storage remained powered throughout.

## Source count boundaries

The [counter](../crates/diagonal-bench/agentbench/count_logic.py) reads
the Git blobs from [the first live implementation](https://github.com/kalinpetrovbg/DiagonalDB/commit/dd135f8ce51a79436dda317a11e0d29abb1364dc).
Run it from a checkout containing that commit.

```sh
python -B crates/diagonal-bench/agentbench/count_logic.py
python -B docs/check_agentbench.py --check
```

The first command prints the inclusive line ranges and raw counts per
file as JSON. The second regenerates the reference traces and checks
the saved run log, source counts and published summaries. It runs
offline and does not start the database containers.

Each nonblank line counts once, including braces, attributes and declarations.
Skip whole-line comments using the syntax of that file. The selected
ranges have no multiline comments. Keep the original formatting.

| Scope | Included |
|---|---|
| Shared | Subscriber state, event dispatch, cursor advancement, offline filtering, resumption, snapshot replacement and listener startup. Add this subtotal once to every engine. |
| DiagonalDB | Rust contract rendering and dispatch, feed restrictions and publication, including the benchmark-only field and feed hook inside the store. |
| Indexed PostgreSQL | Custom schema, indexes, transition function, receipts, publication logic for both endpoints and notifications. Exclude the scan-only index and query branches. |
| Redis | Script parsing, transition logic, indexes, event and history maintenance, lookups, notifications and result encoding. |

Exclude ordinary engine internals, connection and wire handling, process
management, audit-only LOG commands, barriers, assertion and measurement
code, and the synthetic input schedule. All three applications receive
the same scheduled commands, including retries. Their maintained handlers
and receipt lookup logic count. The comparison measures custom logic for
this one workflow. Language formatting, server-side code reuse and the
choice of an embedded API affect the totals. Recount a real integration
separately before extrapolating to development effort.

## Source count results

The [raw totals and ranges](data/agentbench-code.json) use the
[boundaries above](#source-count-boundaries). Each implementation
includes the same 51 lines of subscriber and recovery code.

| Implementation | Shared client | Custom server logic | Total | Fewer lines with DiagonalDB |
|---|---:|---:|---:|---:|
| DiagonalDB | 51 | 93 | 144 | Reference |
| Indexed PostgreSQL | 51 | 175 | 226 | 36.3% |
| Redis | 51 | 151 | 202 | 28.7% |

For each alternative divide the difference by its own total. For
PostgreSQL this gives `(226 - 144) / 226`. The two reductions miss
the **50% target**. The scan control shares the PostgreSQL function
and does not enter the decision.

The custom SQL and Lua maintain receipts, both recipient feeds,
conflict rows and peer counts. DiagonalDB supplies these operations
through the agent book. Its adapter still handles typed rows and
the multiplexed subscription. These counts apply to the pinned
implementation. They do not measure development time, code quality
or the size of the underlying databases.

## Frozen comparison plan

Use matched tiers of 100 agents and 100,000 tasks, 1,000 and 1 million,
then 10,000 and 10 million. Within each tier cross all three topologies
with 0.1%, 1%, 10% and 50% final density and 1%, 5% and 10% disconnected.
Repeat each cell with seeds 41, 73 and 107. Rotate the first engine
through DiagonalDB, PostgreSQL and Redis across those seeds. Run the
scan control separately. Publish failures and omissions by cell.

Start with 100 agents, 100,000 tasks, 10% density and 5% disconnected
on all three graphs. Publish these nine paired trials before expanding.
A partial tier can support a narrowly scoped finding. It cannot close
20G. If a tier exceeds the resource budget, record the limit and reserve
a separate run on adequately sized hardware for all engines.

Use fresh data, the same storage and host, two CPUs and 2 GiB per engine
for the first tier. Give every driver an identical separate budget of one
CPU and 1 GiB. Keep other benchmarks idle. Freeze any larger tier's budget
in a new revision before collecting its first sample. Publish the exact
Git and image digests, machine, limits, settings, driver and raw samples.
Precompute the deterministic input outside the measured interval.
Keep request encoding, transport, response parsing, event handling and
client CPU in the comparison. Exclude fixture generation, compilation,
initial registration, audit, fault downtime and end-of-trial catch-up
from steady-state rates. Report recovery and replay separately.

Use a serial client with one outstanding mutation at a time. First
calibrate each optimized implementation on a disposable 10,000-task
prefix of the cell with seed 13. Offer all engines 80% of the slowest
observed task rate, rounded down to whole tasks per second, minimum one.
Use an absolute start schedule. Include queueing behind previous requests
and record missed starts. For eligibility, delivered task rates must be
within 5% of the target and one another. Keep unmatched trials visible.

| Metric | Measurement |
|---|---|
| Write to visible | From scheduled write dispatch through decoding the point read with the committed revision. Include synchronous acknowledgement. |
| Write to notification | From the same start through decoding the corresponding recipient batch after a real wakeup. Record each connected recipient separately. |
| Conflict query | From dispatch of a scheduled list query to decoding its last row and count. Exclude audit, resync and setup reads. |
| Rates and resources | Completed tasks and commands per steady-state second, server plus client CPU seconds per task, peak RSS by process, cgroup peak memory and allocated bytes under each data directory. |
| Recovery | From starting the stopped engine to its first correct snapshot. Also record time to verify the retained journal, resume the feeds and finish replay. |
| Client work | Count requests, replies and wakeups separately. No LLM invocation or token cost is inferred from simulated clients. |

Use nearest-rank p50, p95 and p99 on individual samples within each
trial. Report sample counts, all three trial results and medians of
paired ratios per cell. Do not pool percentiles across seeds or discard
slow runs. A percentile with fewer than 1,000 observations is descriptive
only.

## Calibration for the first comparisons

Before measuring matched latency, run a separate unpaced prefix on each
indexed implementation. The [calibration runner](../crates/diagonal-bench/agentbench/calibrate.py)
uses the first 10,000 tasks from each 100,000-task trace with seed 13.
The complete trace targets 10% final conflicts and 5% disconnected
subscribers among 100 agents. Drawing the prefix from the full schedule
preserves the original task order. Its own conflict fraction may vary.

The three runs for each graph use the same commands and the same
verified subscription client. The clock starts before the first
submission and stops before reconnect and audit. Each raw interval ends
at the start of the next task or at the end of active work. It includes
retries, event handling, point reads and scheduled conflict queries.
The full journal, snapshots, receipts and contracts are checked after
each prefix. The prefix ends before the scheduled process restart.

| Graph | Replies per engine including checks | DiagonalDB seconds | PostgreSQL seconds | Redis seconds | Offered tasks/s |
|---|---:|---:|---:|---:|---:|
| Ring | 80,168 | 200.588 | 125.879 | 197.996 | 39 |
| Uniform | 79,814 | 195.628 | 122.108 | 199.321 | 40 |
| Hub | 78,122 | 198.419 | 128.792 | 213.190 | 37 |

All 714,312 replies across the nine runs matched the independent model.
PostgreSQL finished the active portion fastest on all three graphs.
The measurements exclude the final audits and reconnects. All engines
ran in the same fixed order on a single Docker Desktop host with four
logical CPUs available to its Linux VM. Run order and host activity
can affect the results. The PostgreSQL scan control does not set the
offered rate.

For each row, divide 8,000 by the longest full-precision time in seconds.
Round down and use at least one task per second. The resulting offer
applies to all engines, including the separate scan control. These
single unpaced runs set a load for this machine. They cannot establish
a latency or CPU advantage.

The [run manifest](data/agentbench-calibration/summary.json) records
the trace digests, counts, environment, exact image IDs, CPU limits and
raw elapsed nanoseconds for [the tested revision](https://github.com/kalinpetrovbg/DiagonalDB/commit/1c35f5c084b8276a30ad599d5770dea62cd45fd7).
The compressed CSV files contain one row per task in submission order
with independent interval columns in nanoseconds for DiagonalDB,
PostgreSQL and Redis. Download the [ring](data/agentbench-calibration/ring.csv.gz),
[uniform](data/agentbench-calibration/uniform.csv.gz) and
[hub](data/agentbench-calibration/hub.csv.gz) samples.

Check the saved results with Python 3.14 and no running databases.

```sh
python -B docs/check_calibration.py --check
```

To collect a new run, start from a clean Git checkout with the four
container images in the manifest available locally. Use an unused
destination. Allow the engines to run serially and leave other
benchmarks idle.

```sh
python -B crates/diagonal-bench/agentbench/calibrate.py target/calibration
```

## Paced trials

Use the [trial runner](../crates/diagonal-bench/agentbench/score.py)
on the calibrated host with the same Docker images. Every trial creates
four fresh stores, applies the same deterministic input to each and
stops each engine after half of its tasks. The client preserves the
cursors across the stop. Use an unused directory for every new run.

Start with a short instrument check. It uses 400 tasks per engine and
always marks the comparison ineligible for scoring.

```sh
python -B crates/diagonal-bench/agentbench/score.py target/smoke --smoke
python -B crates/diagonal-bench/agentbench/score.py target/smoke --verify
```

At [revision 55b1491](https://github.com/kalinpetrovbg/DiagonalDB/commit/55b149133449c4c181148a143db5091792cfa440)
the ring check matched 4,371 replies and 198 live batches per engine,
including the midpoint restart. The offline check recomputed all
summaries. Each engine had only four scheduled list queries. That
sample cannot support a comparison of p99 latency. An earlier attempt
stopped at the first telemetry handshake because the Linux client
received a Windows line ending. The retry used fresh stores.

For a full cell choose `ring`, `uniform` or `hub` and seed 41, 73 or 107.
The example below runs **100,000 tasks per engine**. At 39 tasks per
second the four active intervals alone take about 2 hours 51 minutes
in total. Reserve additional time for generating traces, compilation,
recovery, end-of-run reads and audit.

```sh
python -B crates/diagonal-bench/agentbench/score.py target/ring-41 --full --graph ring --seed 41
python -B crates/diagonal-bench/agentbench/score.py target/ring-41 --verify
```

The [measured client](../crates/diagonal-bench/agentbench/measured.py)
schedules each half against a monotonic clock. An overdue start runs
immediately. A missed start means earlier work was still in progress
when the next task was due. The lag sample also includes oversleep
when the client had time to wait. The first command is due at the
scheduled task start. Subsequent dependent commands are due when the
previous result has been processed.

The output includes per-engine inputs and summaries in JSON, raw
compressed CSV samples before and after the restart, and an overall
rate check. Each CSV gives the task, metric, issued command, offset
within the active interval and duration in nanoseconds. Visible reads
include the acknowledgement and the verifying point read. A separate
thread timestamps each received durable batch at the feed connection
before the main thread compares it with the expected reply. Timing
includes client request encoding, transport, response parsing and the
cost of checking results. A rate match alone cannot pass the [decision
rule](#decision-rule).

The runner records server cgroup CPU deltas and client process CPU.
CPU samples include a small cost for the server counters. The server
probe records the allocated data directory size in KiB, cgroup memory
peak in bytes and the resident high water marks in KiB of processes
visible at each boundary. Peaks can include startup, input staging
and filesystem cache. Short-lived processes can exit between probes.
The Rust build runs in a separate container. Recovery starts before
the engine container restarts and ends when the host learns that the
client verified the first snapshot. This interval includes staging a
new client, connection setup and the preceding journal comparison.
Journal checks and replay also have separate timers.

Use `--verify` to recompute the latency summaries, throughput and
eligibility from the saved samples and counters without starting Docker.
This verifies the recorded measurements. Repeating the database checks
requires a new live run.

## Partial ring run

One DiagonalDB run completed with seed 41, 100 agents and 100,000 tasks
on the ring. The indexed PostgreSQL run was intentionally stopped.
Redis and the scan control did not start. This is an incomplete cell.
It cannot establish a relative performance advantage.

| DiagonalDB observation | Result |
|---|---:|
| Effective rate | 38.995 tasks/s |
| Verified replies | 949,392 |
| Live batches | 51,117 |
| Conflict query p99 across 1,000 queries | 6.978 ms |
| Write to visible p99 | 275.867 ms |
| Write to notification p99 | 56.153 ms |
| Combined CPU per task | 2.134 ms |

The active schedule includes backlog. Slow writes can increase visibility
latency even with the offered average rate. Notification samples cover
only actionable changes at connected recipients. See the [run parameters](data/agentbench-ring41/trial.json),
[phase summaries](data/agentbench-ring41/result.json) and raw intervals
[before](data/agentbench-ring41/before.csv.gz) and [after](data/agentbench-ring41/after.csv.gz)
the midpoint restart. All expected journal records, retries and lists
matched. The [local release decision](../ROADMAP.md#20h-real-world-multi-agent-pilot-p0-decision-gate)
keeps the matched trial and live pilot open.

## Decision rule

1. Any wrong reply, lost acknowledgement, missing event, duplicate
   application of a retry, storage error or failed recovery disqualifies
   the run. Investigate and rerun all matched implementations under a new
   recorded revision if the workload or harness changes.
2. Within each cell require the **same metric**, either conflict-query
   p99 or CPU seconds per task, to be at most half of **each** indexed
   competitor's value. Require median paired ratios at or below 0.50
   and at least two of three seeds meeting that threshold against both.
   The scan control cannot satisfy this gate.
3. For each indexed competitor require median paired p99 ratios no higher
   than 1.20 for both write-to-visible and write-to-notification. Report
   regressions even when another metric improves. A cell missing enough
   valid samples or matched rates remains inconclusive.
4. Separately target at least 50% fewer application-specific source lines
   than each optimized alternative. Count physical nonblank, non-comment
   lines in the maintained workflow, including custom SQL, Lua, client
   transitions, retries, deduplication, cursor handling and recovery.
   Exclude engine internals, unmodified general drivers, transport framing,
   test setup, fixtures, auditing and measurement. Publish the file and
   line ranges, exclusions, raw totals and runnable counting script before
   reporting a reduction. Count equivalent shared application code for
   every engine. Report database-specific server logic separately as a
   subtotal. A zero denominator is undefined.

Report both engineering and performance outcomes, including negative
ones. Review topology, density, scale and resource limits before deciding
whether to narrow the workflow or change the design. A live ERP pilot and
a complete comparison remain prerequisites for distributed storage.
