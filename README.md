<div align="center">
  <img src="diagonalDB-logo.svg" width="128" alt="DiagonalDB logo"/>
</div>

# DiagonalDB

**Beyond Rows. Beyond Columns.**

**The AI Agents-First Database for Autonomous Coordination, State Reconciliation and Conflict Detection.**

**Which tasks need my attention, and who can resolve them?**

One `DIAGONAL` query answers both questions. Each agent records its own
statement in a paired matrix. When reports disagree or the server
processes a missed deadline, DiagonalDB shows both agents the task and the reason.
A correction updates both lists and their counts in the same transaction.
The original statements remain available for review.

[Website](https://kalinpetrovbg.github.io/DiagonalDB/) · [Interactive demo](https://kalinpetrovbg.github.io/DiagonalDB/#playground) · [Try Studio](#explore-diagonaldb-studio) · [Download 1.0.0](#download-diagonaldb-100) · [Run two agents](#the-agent-to-agent-use-case) · [See the evidence](#agentbench-results) · [Choose an API](#choose-an-api) · [Explore the matrix](#why-the-diagonal-matters) · [Documentation](docs/README.md) · [Roadmap](ROADMAP.md) · [Performance Roadmap](PERFORMANCE_ROADMAP.md)

## Who decides between 100 and 98?

The [1.1 development engine](docs/resolution.md) can bind a dispute
policy before either party knows the outcome. Run the same disagreement
through human review, tolerance, a designated authority, verified evidence,
a voting panel and two-party agreement. Inspect the accepted value alongside
both original statements. This example uses a separate embedded Rust book.

```sh
cargo run --locked -p diagonal-store --example resolution
```

## Explore DiagonalDB Studio

[Open the Studio guide](docs/studio.md) to try the interactive matrix
from a source checkout. Correct Inventory's report from 98 to 100 and
watch two counts change. Select an earlier revision to see why the task
was open. The browser uses a private, temporary database on this machine.

```sh
cargo build --locked -p diagonal-server
python -B drivers/studio.py
```

Open [127.0.0.1:7656](http://127.0.0.1:7656/). Studio is available on
the main branch and was added after the 1.0.0 downloads below.

### Use the 1.1 development clients

[Build the Python wheel and Node.js package](docs/client-packages.md)
to connect an application to the local 1.0.0 server. The Python wheel
includes the `diagonaldb` CLI. Query the current task list or inspect a
previous revision with one agent's private credential file.

```sh
diagonaldb --credential sales.key diagonal
diagonaldb --credential sales.key diagonal --at 4
```

These are local alpha builds. The [installation guide](docs/client-packages.md#verify-the-installed-packages)
covers the Linux integration test and the Windows CLI limitation.

## Download DiagonalDB 1.0.0

[Version 1.0.0](https://github.com/kalinpetrovbg/DiagonalDB/releases/tag/v1.0.0)
runs on one trusted machine. Each archive includes the Rust database
server, Python and JavaScript clients, MCP tools and working examples.
The server runs without a Rust toolchain, external database or model API.

| Platform | Download | Verify and install |
|---|---|---|
| Windows x64 | [ZIP](https://github.com/kalinpetrovbg/DiagonalDB/releases/download/v1.0.0/diagonaldb-1.0.0-windows-x86_64.zip) | [PowerShell instructions](docs/installation.md#windows-x64) |
| Linux x86-64 (glibc) | [tar.gz](https://github.com/kalinpetrovbg/DiagonalDB/releases/download/v1.0.0/diagonaldb-1.0.0-linux-x86_64.tar.gz) | [Shell instructions](docs/installation.md#linux-x86-64) |

Download [SHA256SUMS](https://github.com/kalinpetrovbg/DiagonalDB/releases/download/v1.0.0/SHA256SUMS)
and verify the archive before extracting it. Review the [license](LICENSE)
before use. Commercial or production use requires prior written permission.

**Windows signing.** Both Windows executables in 1.0.0 are unsigned. Windows
Application Control may block them even when the SHA-256 checksum
matches. Use an environment where your policy permits the binaries. Keep
application controls enabled. See the [signing guide for future releases](docs/windows-signing.md).

### Run five agents

From the extracted directory, run the [five-agent example](docs/erp.md)
with Python 3.10+. It starts a temporary server and uses synthetic data.

```powershell
# Windows
python -B drivers/erp.py --server bin/diagonal-server.exe
```

```sh
# Linux
python3 -B drivers/erp.py --server ./bin/diagonal-server
```

```text
Five agents, three exceptions at revision 11, zero at 14.
```

Finance flags a failed invoice for human review, inventory corrects a
stock count and procurement sends a late acknowledgement. All three
changes happen in a restored copy. Reopening the original shows the
same three exceptions. No external records or funds change.

[Start a persistent agent server](docs/installation.md#keep-a-local-agent-database)
or [build from source](docs/first-steps.md). The agent API uses
authenticated plaintext TCP on loopback. Review the
[backup and retention limits](docs/installation.md#compatibility-and-recovery)
before storing long-lived data.

## The agent-to-agent use case

**Sales requested 100 units. Inventory reported 98 while sales was offline.**

When sales reconnects, it can read the missed change and see exactly
which request needs a decision. A retry leaves the count unchanged.

| Revision | What happens to `issue-456` | What both agents see |
|---|---|---|
| 3 | Sales expects `i:100`. | Pending. No conflict while inventory is working. |
| 4 | Inventory reports `i:98`. | One open contract with reason `VALUE`. A retry returns revision 4. |
| 5 | Inventory corrects its report to `i:100`. | Both lists clear. A read at revision 4 still shows the difference. |

Run this [two-process example](docs/agent-adapters.md#run-the-two-process-check)
from the repository root with stable Rust, Python 3.10+ and Node.js 20+.
It creates temporary credentials and starts a local server. No model,
API key or external ERP is needed.

```sh
cargo build --locked -p diagonal-server
python -B drivers/check_agents.py
```

Sales uses the Python MCP adapter. Inventory uses a Node.js adapter to
import a typed result from an A2A task. The [contract rules](docs/agent-contracts.md#transition-rules)
distinguish a missing report from an explicit null, an unknown outcome
and a failure. A pending task becomes overdue when the scheduler processes
its deadline. The agents decide how to investigate and correct a report.
Agreement alone cannot prove that the stock actually moved.

### Two open contracts, one partner

The [offline Rust example](crates/diagonal-store/examples/agents.rs)
shows why DiagonalDB keeps two counts. Accounting reports a failed
invoice and misses a separate acknowledgement deadline. Finance has
two problems to resolve with the same partner.

```sh
cargo run --locked -p diagonal-store --example agents
```

```text
Finance has 2 open contracts with 1 peer.
check-124   Overdue   Deadline
invoice-123   Mismatched   Failed
After the correction and late acknowledgement both lists are empty.
```

The example reopens the database before resolving either task. Clients
can [resume from a saved revision](docs/agent-contracts.md#follow-one-agents-changes)
within the last 64 changes per agent. A larger gap requires a fresh
snapshot. [Contract history and retry receipts](docs/agent-history.md#what-is-retained)
currently have no expiry.

## AgentBench results

The [live delivery checks](docs/agentbench.md#live-delivery) compared
DiagonalDB, indexed PostgreSQL, Redis and a PostgreSQL scan control
against an independent model. Each run used 100 simulated agents and
400 tasks. The three graphs covered a busy hub, a ring and uniformly
chosen partners.

| What we checked | Result across all three graphs |
|---|---|
| Correctness | All 13,792 replies matched per implementation. |
| Event delivery | All 769 wakeups and 1,238 live recipient batches matched per implementation. |
| Recovery | All 12 process restarts preserved every acknowledged journal entry checked. |
| [Application code](docs/agentbench.md#source-count-results) | 144 lines for DiagonalDB, 226 for indexed PostgreSQL and 202 for Redis. The reduction fell short of the 50% target. |

In [nine calibration runs](docs/agentbench.md#calibration-for-the-first-comparisons),
each database processed 10,000 tasks on each graph. PostgreSQL finished
the active portion fastest on all three. These single runs set the
offered rates for the [100,000-task trials](docs/agentbench.md#paced-trials).
DiagonalDB completed the [first paced run](docs/agentbench.md#partial-ring-run).
The comparison stopped early, so relative latency and CPU costs remain open.

### Rehearse a backup and restore

Run the [packaged example](#run-five-agents) or build it from the
repository root. The [recovery walkthrough](docs/erp.md) explains how
to verify permissions, retry a write and inspect an earlier revision.

```sh
cargo build --locked -p diagonal-server
python -B drivers/erp.py
```

## Choose an API

| What you need | Start here |
|---|---|
| Typed tasks, deadlines, corrections and per-agent notifications | [AgentBook and the local agent server](docs/agent-contracts.md) |
| Agent clients or tools | [Python, Node.js, MCP and A2A task imports](docs/agent-adapters.md) |
| A distinct ID for each shipment and reporting period | [ExchangeBook](docs/exchanges.md) or [the warehouse service](#local-server) |
| One current statement per direction and a count of unresolved partners | [Paired matrix in Rust](#rust-api) or [matrix MCP tools](#mcp-server) |

The two server modes have separate credentials and data directories.
Both use plaintext connections for trusted local use. The agent service
binds to loopback. The A2A adapter imports structured task results.
Remote A2A transport and distributed storage remain outside this setup.

## Try it

**London reports 120 cases sent. Paris reports 118 received.** The Paris
team is also waiting for Berlin to confirm a separate delivery of 70 cases.

With `db.diagonal("Paris")?`, the team knows exactly who to call and why.

| Partner | Paris reports | Partner reports | Next action |
|---|---:|---:|---|
| Berlin | 70 | Missing | Ask Berlin to confirm receipt. |
| London | 118 | 120 | Check the two-case difference against the delivery record. |

Paris corrects its count to 120. That single write clears the issue for
both warehouses. When Berlin confirms 70, the list is empty.

Run the demo from the repository root with stable Rust and Cargo.
Watch the count drop from **2** to **1** to **0**.

```sh
cargo run --locked -p diagonal-bench -- pilot
```

The demo uses a temporary directory, reopens the store after each batch
and checks every result.

[Inspect the input CSV](crates/diagonal-bench/data/warehouse.csv) · [Try your own reports](docs/first-steps.md#prepare-a-first-sample)

## When the totals agree

**London and Paris both report 200 cases. Two deliveries still need
attention.** Paris counted two fewer cases on delivery A and two more on
B. The errors cancel out in a daily total.

| Delivery | London sent | Paris received |
|---|---:|---:|
| A | 120 | 118 |
| B | 80 | 82 |

With the Rust [exchange book](docs/exchanges.md), one call to
`book.diagonal("Paris")?` returns both deliveries and a count of **one
partner**. Revisit the list at an earlier revision or subscribe to
changes. If the connection drops, resume from the last revision you
processed.

```sh
cargo run --locked -p diagonal-store --example deliveries
```

The demo corrects both deliveries, replays a missed update after a
restart and confirms that the original reports remain available.

## Why the diagonal matters

**Read the count in one lookup. Get the details in one query.**

Paris appears on both axes. Where its row meets its column, the database
keeps a running count of partners with conflicting or missing reports.
Each unresolved pair counts once at each end.

![The diagonal counts for London, Paris, Berlin and Athens go from 1, 2, 1, 0 to all zeros after two updates.](docs/img/warehouse.svg)

| Question | Rust query | Result before corrections |
|---|---|---|
| How many partners need attention? | `db.get("Paris", "Paris")?` | 2 |
| What did each side report? | `db.mirror("Paris", "London")?` | 118 and 120 |
| Which partners need attention? | `db.diagonal("Paris")?` | Berlin and London, with missing values marked |
| What did everyone report, including matches? | `db.row_and_column("London")?` | Berlin (40 / 40) and Paris (120 / 118) |

DiagonalDB updates the reports, counts and a sparse index of differences
in a single transaction. Your application can call `diagonal()` as soon as
a report arrives, without waiting for a batch comparison. Each paired
query reads both sides at one snapshot, even during corrections.

The [agent book](docs/paired-matrix.md#how-agents-use-the-diagonal) uses
two related counts. An agent's links to task IDs identify the individual
exceptions. The links between agents count how many distinct partners
are involved. Resolving one task can leave another open with the same
partner.

## Four database models, one logistics network

| Database | Data model | A question an operator can ask |
|---|---|---|
| [PostgreSQL](https://www.postgresql.org/about/) | Relational tables | Which customer orders belong to this shipment? |
| [Apache Cassandra](https://cassandra.apache.org/doc/latest/cassandra/architecture/overview.html) | Distributed wide-column storage | Which tracking events are stored under this shipment ID? |
| [ClickHouse](https://clickhouse.com/docs/get-started/about/intro) | Column-oriented analytics | Which routes had the longest average delivery times last month? |
| **DiagonalDB** | **Paired matrix with a computed diagonal** | **Which partners reported a different quantity, and who has yet to confirm?** |

## When it fits

When most interactions agree, a consumer can concentrate on the few that
need a decision. The current engine keeps this list up to date as each
side sends or corrects a report. Use the same idea for a delegated task,
a delivery or a measurement that two systems record independently.

| Application | What you can do with DiagonalDB |
|---|---|
| Agent coordination | Follow failed, mismatched and overdue tasks across disconnects and explicit corrections. |
| Warehouse transfers | Spot short deliveries and follow up on missing receipts before closing the day. |
| Electricity interchange | Check where grid operators' measurements differ after aligning flow directions. |
| Intercompany balances | Flag differences between one company's receivable and its partner's payable before closing the books. |
| Network monitoring | Find connections marked as up at one end and down at the other. |

### Choosing what to compare

A matrix stores **one current scalar per side per pair**. Agree on the
identifiers, units and period before writing. If two warehouses exchange
several shipments a day, comparing daily totals can hide an error on an
individual shipment. Use an [exchange book](docs/exchanges.md) for a
shared delivery ID and a history of corrections across periods.

Comparison is exact and type-sensitive. A stored null differs from an absent
report. If neither side reports, the database has no evidence of a transfer.
For raw matrix writes, the application supplies the reporter identity
and any expected schedule. The local agent service authenticates each
reporter and supports explicit deadlines. The current agent rule compares
typed outcomes exactly. Define any unit conversions before submission.

## Electricity interchange

**Which of 180 pairs need a second look?** Run DiagonalDB against
[340 public EIA-930 reports](docs/phase2-reconciliation.md) from a single
hour of electricity exchange between grid operators.

The replay finds **72 pairs to check**. In 52 cases the measurements
differ, and in 20 there is only one report. The other 108 pairs agree.

```sh
cargo run --release --locked -p diagonal-bench -- interchange
```

In the [sample](crates/diagonal-bench/data/interchange.csv), `P049` has four
partners and a diagonal count of **2**. The two cases call for different checks.

- **Check the readings.** After aligning flow directions, `P049` and `P070`
  report 910 and 916 MWh, a difference of 6 MWh.
- **Check reporting coverage.** `P049` reports 929 MWh for `P010`. There
  are no reports from `P010` for any partner in this hour. First establish
  whether the dataset should include its side of the exchange.

The offline replay checks every pair against an independent map in three
submission orders. A separate simulation adds a late report, a duplicate
and a correction. The published sample contains no edit history.

## Rust API

In a Rust binary project next to a checkout named `DiagonalDB`, add
`diagonal-store` to the dependencies in `Cargo.toml`.

```toml
[dependencies]
diagonal-store = { path = "../DiagonalDB/crates/diagonal-store" }
```

Put this example in `src/main.rs` and run `cargo run` from that project.
It uses the three reports involving Paris. Start with a fresh data directory.

```rust
use diagonal_store::{Options, Store, Tx, Value};

fn main() -> diagonal_store::Result<()> {
    let db = Store::open_paired("warehouse-day-1", Options::default())?;
    let mut reports = Tx::new();
    reports.set("London", "Paris", 120)
        .set("Paris", "London", 118)
        .set("Paris", "Berlin", 70);
    db.commit(reports)?;

    assert_eq!(db.get("Paris", "Paris")?, Some(Value::Int(2)));
    for d in db.diagonal("Paris")? {
        println!("{}  {:?} / {:?}", d.peer, d.values.forward, d.values.reverse);
    }

    let mut correction = Tx::new();
    correction.set("Paris", "London", 120);
    db.commit(correction)?;

    assert_eq!(db.get("London", "London")?, Some(Value::Int(0)));
    let remaining = db.diagonal("Paris")?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].peer, "Berlin");
    assert_eq!(remaining[0].values.reverse, None);
    Ok(())
}
```

`scan_differences(name)` recomputes the list from the row and column.
`verify_diagonal(name)` checks the stored count and index against a scan
at the same snapshot. See the [storage API](docs/phase1-engine.md#names-and-cells)
for transactions, plain tables and aggregation.

## Local server

London and Paris can report deliveries through separate connections.
Each site has its own key and can only change its side. A correction
updates both lists. A historical read shows what the operator saw before
the correction.

```sh
docker compose up --build --wait
python drivers/demo.py
```

Docker generates the demo keys once and keeps them with the data in a
named volume. The demo uses Python 3.10+. The service listens on localhost
and uses an unencrypted connection. Keep it on a trusted machine.

[Use Python or Node.js](docs/clients.md) · [Run with Cargo and explore the query language](docs/server.md)

## MCP server

Use the [agent MCP adapter](docs/agent-adapters.md#mcp-tools) for
authenticated contracts and notifications. The original Rust server
below exposes the base matrix operations.

Start the Model Context Protocol server from the repository root.

```sh
cargo run --release --locked -p diagonal-mcp -- --data warehouse-mcp
```

Send one JSON-RPC message per line over standard input. In a fresh store,
the second call returns Berlin and London with the two sets of reports above.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"write","arguments":{"ops":[{"op":"set","row":"London","column":"Paris","value":120},{"op":"set","row":"Paris","column":"London","value":118},{"op":"set","row":"Paris","column":"Berlin","value":70}]}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"diagonal","arguments":{"row":"Paris"}}}
```

Both modes offer `get`, `row`, `column`, `write`, `aggregate` and `stats`.
Paired mode is the default and adds `mirror`, `row_and_column` and
`diagonal`. The `diagonal` method can be `index` (default), `scan` or
`verify`. Both peer lists accept `limit` (default 100), which truncates the
reply while preserving the total count. See the [tool schemas](crates/diagonal-mcp/src/tools.json).

### Docker

```sh
docker build -t diagonaldb-mcp .
docker run -i --rm -v diagonaldb-paired:/data diagonaldb-mcp
```

## Read and write costs

The measurements below cover matrix storage and numeric reconciliation.
See [AgentBench results](#agentbench-results) for agent contracts and
event delivery.

Maintaining the counts and index saves work when listing a few differences
repeatedly. It also costs extra writes and storage.

![Indexed and plain reads, writes and sealed sizes at two levels of disagreement](docs/img/paired-costs.svg)

In a [synthetic benchmark](docs/paired-matrix.md#measurements) with 82
differences among 8,192 partners, the indexed list took 32.70 µs at the
median. Joining a plain row and column took 2,681.19 µs. Median single-cell
commit time rose from 2.50 to 4.50 µs. When every pair differed, the plain
scan was faster.

A [second experiment](docs/phase2-reconciliation.md#read-costs) compared
the index and a single-snapshot scan on the same paired store. The index
led at 50% disagreement and the scan led at 75%. The results at 90% were
close. A [follow-up with 262,656 reads](docs/paired-experiments.md#read-policy)
found that the best method also depends on row width and recent edits.
`diagonal()` uses the index. Choose `scan_differences()` to try a scan.

In a [repeat with indexed SQL](docs/paired-experiments.md#indexed-sql-comparisons),
the same 82 differences took **32.10 µs** to retrieve in the embedded
DiagonalDB program, **54.30 µs** with SQLite in Python and **169 µs** with
PostgreSQL over a local socket. These medians include different client
costs. The programs also use different durability settings.

Physical placement is a separate choice. By default, `(row ID + column ID) mod N`
places both reports on the same storage lane among `N` lanes. In an
[earlier mixed workload](docs/paired-experiments.md#lane-placement), diagonal
placement led with two writers accessing every eighth position on eight
lanes. Pair hashing led with four. All three layouts maintain the same
diagonal counts and list of differences.

### From a report to the operator's list

In [nine replays of a public electricity sample](docs/operator-workflow.md),
all three databases returned every expected list. The median of three p99
times from report submission to receipt of the complete list was **12.57 ms**
for DiagonalDB, **13.49 ms** for PostgreSQL and **181.54 ms** for ClickHouse.
PostgreSQL had the lowest median cycle time. Client costs and write
guarantees differed. DiagonalDB handles the comparison inside the exchange
book, so each client can ask for its list without writing reconciliation SQL.

### Concurrent updates

**Four writers reached a median of 325,101 commits per second** while
also reading one list of differences per eight commits. Across the same
54 synthetic workloads, the previous version reached 59,386 commits per
second. Median commit p99 fell from 244 to 51 µs. The
[before-and-after study](docs/commit-contention.md) uses `Durability::Write`,
which hands log records to the operating system. The default `Sync` mode
also waits for disk synchronization.

**What if four writers share two logical CPUs?** In a separate
[180-run study](docs/cpu-pressure.md), median throughput in `Write` rose
from 178,844 to 320,464 commits/s on two CPUs. Median CPU time per commit
fell from 6.69 to 5.74 µs. With `Sync` on the same virtual disk, throughput
improved in only four of 12 matched comparisons on two CPUs.

In a [separate study of synchronized commits](docs/sync-commits.md),
four writers shared one log synchronization across **2.32 commits** on
average. On the test VM, a synchronization was running during 98.75%
of their combined commit time. The study also checks that each profiled
writer waited for its own record to reach the synchronized log.

A [follow-up with 84 trials](docs/sync-groups.md) tested an extra
100 µs wait under contention. Median throughput rose 9.3% with four
writers, below the 15% target. The default keeps the original policy.
The [process recovery test](docs/process-recovery.md) also verified
acknowledged writes during interrupted commits, sealing and compaction.

### Single-machine capacity

The [capacity test](docs/capacity.md) loaded **40 million live reports**
in batches of 1,000, edited eight existing pairs and checked every value
after reopening the store. On the test VM the sealed store reopened in
3.13 seconds with a warm operating system cache. This measures raw
reports. An agent contract also retains events, receipts and projections,
so its [storage footprint](docs/agent-history.md#what-is-retained) differs.

## Development and storage

The Rust workspace uses local crates and the standard library.

```sh
cargo test --locked --workspace
cargo run --release --locked -p diagonal-bench -- paired --quick
cargo run --release --locked -p diagonal-bench -- density --snapshot --quick
```

Use one process per directory. `Store::open` and the MCP flag `--plain`
select a plain sparse table with separate axes and a writable diagonal.
Keep plain and paired stores in separate directories. The current `DGM2`
format rejects `DGM1` stores. Use the original reader for older data.
There is no automatic migration.

- [Documentation index](docs/README.md) and [first steps](docs/first-steps.md)
- [Agent contracts](docs/agent-contracts.md), [adapters](docs/agent-adapters.md) and [history](docs/agent-history.md)
- [AgentBench workload, evidence and decision criteria](docs/agentbench.md)
- [Pair semantics, measured costs and SQLite control](docs/paired-matrix.md)
- [Electricity replay and single-snapshot reads](docs/phase2-reconciliation.md)
- [Choosing a read path, placing writes and comparing indexed SQL](docs/paired-experiments.md)
- [Sparse storage, concurrency and recovery](docs/phase1-engine.md)
- [Diagonal and banded placement experiments](docs/diagonal-storage.md)
- [Independent lane simulator](docs/phase1f-placement.md)

## License

[Proprietary Software License](LICENSE). Copyright © 2026 Kalin Petrov.
All rights reserved.
