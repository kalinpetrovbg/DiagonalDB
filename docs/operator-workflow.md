# From a new report to an operator's list

[Documentation](README.md) · [EIA-930 replay](phase2-reconciliation.md) · [Agent workload](agentbench.md)

This comparison measures numeric delivery reports and complete operator
lists. The [agent comparison](agentbench.md) also checks typed contracts,
deadlines, receipt reuse and event delivery. Its latency measurements
require a separate workload.

## Decision rule

Set before timing the three systems. A local operator needs to see every
unresolved pair for the reporting site, including the two signed values
and any missing side, in peer order. After one acknowledged write, allow
one read and no application-maintained table of differences. Require an
exact answer on **every** check. The latency target is **100 ms** at
p99, evaluated as the median of three fresh trials' p99 values. This target represents
interactive use on this machine. A production SLA would need its own test.

Use the [published hour](phase2-reconciliation.md#published-reports).
The fixture already expresses both sides in the smaller code's direction.
Reuse the [simulated arrival sequence](../crates/diagonal-bench/src/interchange.rs)
in file order. Delay one report, change another by 1 MWh and duplicate
a third. Finish with the late report and the correction. Check the
reporter's list after each of 342 submissions and all 85 endpoints at
submissions 340 and 342. Expect 74 and 72 open pairs respectively.
Only the 342 write and read cycles enter the latency distribution.

Report client round trips, write acknowledgement, time to receive the
whole list and storage for each implementation. Publish query and index
definitions and the application work needed to maintain current results.
A shared pass establishes feasibility. Only claim a speed lead if the
slowest trial p99 beats both alternatives' best trial p99 under comparable
conditions. Separately assess whether a native API removes reconciliation
logic from the application and what that costs.

## Results

All **4,608 lists** matched across nine replays. DiagonalDB and PostgreSQL
met the target. ClickHouse exceeded it in every trial for this pattern
of synchronous single-row inserts. The typical full cycle was quickest
with PostgreSQL. Its range of trial p99 values overlapped DiagonalDB's.
The clients also differ, so the results establish no general speed lead.

Each row covers 342 cycles. Times are milliseconds. Storage is in KiB.
The median row takes each column's median across trials.

| Database | Trial | Probe p50 | Write p50 | Write p99 | Cycle p50 | Cycle p99 | Storage KiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| DiagonalDB | 1 | 0.94 | 7.96 | 10.24 | 9.19 | 12.57 | 55.94 |
| DiagonalDB | 2 | 0.95 | 7.96 | 56.05 | 9.09 | 57.45 | 55.94 |
| DiagonalDB | 3 | 0.98 | 7.74 | 10.78 | 8.88 | 12.44 | 55.94 |
| DiagonalDB | Median | 0.95 | 7.96 | 10.78 | 9.09 | 12.57 | 55.94 |
| PostgreSQL | 1 | 1.49 | 4.73 | 7.51 | 6.47 | 9.99 | 136.00 |
| PostgreSQL | 2 | 1.09 | 4.43 | 9.17 | 5.99 | 13.49 | 136.00 |
| PostgreSQL | 3 | 1.10 | 4.63 | 50.25 | 6.26 | 52.53 | 136.00 |
| PostgreSQL | Median | 1.10 | 4.63 | 9.17 | 6.26 | 13.49 | 136.00 |
| ClickHouse | 1 | 3.99 | 77.18 | 192.59 | 86.66 | 201.57 | 6.98 |
| ClickHouse | 2 | 3.75 | 75.14 | 172.10 | 84.38 | 181.54 | 6.98 |
| ClickHouse | 3 | 3.67 | 75.27 | 144.31 | 84.40 | 153.20 | 6.98 |
| ClickHouse | Median | 3.75 | 75.27 | 172.10 | 84.40 | 181.54 | 6.98 |

## When the diagonal helps

For a dispatcher who wants a current list, all three systems can supply
it with one read and no auxiliary table managed by the client. A team
already using PostgreSQL has a viable solution for this small workload.
For historical aggregates in a batch pipeline, test ClickHouse with
representative batches before choosing an ingestion design.

DiagonalDB earns its place when several clients need the same rules for
missing reports, corrections and reopening differences. The API owns
those rules. It also exposes a [resumable feed](exchanges.md#follow-an-operators-list)
of changes to that same list. This replay measures the read path after
writes. It does not time the feed or compare SQL notification systems.
The trade-off is maintaining the paired cells, index and history on each
change. The exchange book retains all revisions in memory. An operator
with a large archive needs a separate capacity test.

## What each client does

All three clients normalize a pair to the smaller and larger code and
identify the reporting side. The [driver](../crates/diagonal-bench/operator_workflow.py)
submits rows in file order using one period and one exchange per pair. Its
independent reference map looks up each directed value by reporter and
peer. It compares all returned rows in order and includes zero, negative
values and the missing marker `NA`. An error stops the trial.

| Implementation | Write and read | Work owned by the application |
|---|---|---|
| [DiagonalDB](../crates/diagonal-bench/src/operator_workflow.rs) | One `commit` with `sent` or `received`, then `diagonal(site)` | Map the hour and pair to an exchange ID. Pick the other endpoint for display. |
| PostgreSQL | One insert, then one query with `DISTINCT ON`, filtered aggregates and `IS DISTINCT FROM` | Assign an arrival sequence, define two indexes, select each side's latest value, group and compare them. |
| ClickHouse | One insert, then one grouped query with `argMaxIf` and `countIf` | Assign a sequence, define the sort key, find the latest value on each side and distinguish a missing value from zero before comparing. |

The full DDL and SQL are in `PG_SCHEMA`, `PG_LIST`, `CH_SCHEMA` and
`CH_LIST` in the driver. PostgreSQL uses B-tree indexes on
`(a,b,side,seq DESC)` and `(b,a,side,seq DESC)`. ClickHouse orders its
MergeTree by `(a,b,side,seq)`. Both SQL tables retain all 342 arrivals.
DiagonalDB stores the current paired cells and a journal of 341 changes.
The identical retry leaves its revision unchanged. This distinction
matters for applications that must audit every attempted submission.

## What the timer includes

The Python process starts the clock before preparing the write and read.
The first interval ends after the write response. The second ends when
the complete sorted list has crossed the pipe back to the host. Both
include the client, Docker transport and response decoding. Verification
and the two all-site sweeps run outside the timer. A separate 31-sample
probe measures each persistent client's one-request path before loading
the data. No probe cost is subtracted. Percentiles use nearest rank.

- **DiagonalDB** runs a Rust process with a private temporary directory,
  a buffered line protocol and the default synchronized log. The probe
  echoes a constant. The same process reads the committed revision.
- **PostgreSQL** runs `psql` over a Unix socket, with autocommit, `fsync`
  and `synchronous_commit` on. A following statement in the same session
  reads the committed data. The probe runs `SELECT 1`.
- **ClickHouse** uses a Python HTTP client in the server's isolated
  network namespace. The probe runs `SELECT 1`. Each synchronous insert
  uses `async_insert=0` and the table sets `fsync_after_insert=1`. Reads
  go to the same server after the insert response. One insert per report
  creates many small parts. An analytical batch loader would issue fewer
  inserts, changing when an operator can see each report.

There is one writer, no concurrent readers and no replication. We check
read visibility after acknowledgement. These options provide different
failure guarantees. This comparison does not test a power failure.

Storage is a snapshot after the last check. DiagonalDB sums logical
file lengths including its active log. PostgreSQL measures
`pg_total_relation_size` including indexes and excluding cluster WAL.
ClickHouse sums active part sizes in `system.parts`. Background merges
can change that figure. None includes client memory or the whole server.
The columns cannot support a general storage ranking.

## Reproduce the comparison

The [decision rule](https://github.com/kalinpetrovbg/DiagonalDB/commit/ced0b08246f743e6363f9d98030a9c8264ad60fb)
precedes the [measured runner](https://github.com/kalinpetrovbg/DiagonalDB/commit/921e6d412ed364fb61c5c56fd70a05a4957b25b1).
On 2026-12-13 the host used Python 3.14.7 on Windows and Docker Desktop
on an Intel Core i5-9300H. Rust 1.100.1, PostgreSQL 17.11 and ClickHouse
25.8.12.129 ran in sequence. Each engine container had two logical CPUs
and 2 GiB with swap disabled. The ClickHouse HTTP helper ran separately.
Each trial used an empty store or a new table in the same engine container.
The container images are named in the driver. Record the actual versions
when rerunning because image tags can move.

From a clean Git checkout with Docker and Python 3.10+ run the following
commands in a UTF-8 shell. The runner compiles the Rust source from
`git archive HEAD` and uses disposable storage without published ports.
On Windows PowerShell use `| Set-Content -Encoding utf8 run.csv` in place
of redirection if the shell defaults to UTF-16.

```sh
python crates/diagonal-bench/operator_workflow.py > run.csv
python docs/check_operator.py --input run.csv
python docs/check_operator.py --check
```

The [recorded samples](data/operator.csv) contain nanoseconds for each
probe and cycle. The result field is the probe reply, number of rows or
file bytes according to the row kind. The offline check recomputes all
table entries and compares list lengths across trials. Run the full
driver for the value-by-value check.
