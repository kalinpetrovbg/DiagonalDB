<div align="center">
  <img src="diagonalDB-logo.svg" width="128" alt="DiagonalDB logo"/>
</div>

# DiagonalDB

**Beyond Rows. Beyond Columns.**

**The AI Agents-First Database for Autonomous Coordination, State Reconciliation and Conflict Detection.**

*Built for machines. Designed for autonomous collaboration.*

DiagonalDB is a Rust database built around a paired matrix and a computed
diagonal. Its mission is to make the unresolved state of autonomous
collaboration directly queryable: **who owes whom a result, whose reports
disagree, and what needs attention next.**

The engine already maintains two-sided reports, a transactional count of
unresolved partners, a sparse discrepancy index, and revision history
through the exchange book. An update that resolves a discrepancy clears
it for both endpoints. The [local agent API](docs/agent-contracts.md)
uses this invariant for typed contracts, acknowledgements and reported
outcomes. It distinguishes open tasks from affected peers.

The embedded Rust API and a loopback server support agent contracts.
[Agent subscriptions](docs/agent-contracts.md#follow-one-agents-changes)
can resume after a disconnect. [Python, Node.js and MCP clients](docs/agent-adapters.md)
can delegate and reconcile contracts. A Node.js adapter imports typed
outcomes from A2A 0.3.0 tasks. See the [AI Agents-First roadmap](ROADMAP.md#phase-3a-ai-agents-first-reconciliation-engine)
for acceptance tests and the competitive validation gate.

[Agent use case](#the-agent-to-agent-use-case) · [Run the demo](#try-it) · [Track deliveries](#when-the-totals-agree) · [Explore use cases](#when-it-fits) · [Replay real data](#electricity-interchange) · [Embed in Rust](#rust-api) · [Start with Docker](#local-server) · [Connect via MCP](#mcp-server) · [See benchmarks](#read-and-write-costs) · [Roadmap](ROADMAP.md)

## The agent-to-agent use case

Consider autonomous agents that each own part of an ERP workflow.
A finance agent requests that an accounting agent post an invoice.
A sales agent expects inventory to issue 100 units. Each side records
its own statement rather than trusting another agent's memory.

| Contract | Expected by requester | Reported by executor | Next action |
|---|---|---|---|
| Invoice 123 | Posted | Failed | Investigate failure |
| Stock issue 456 | 100 units | 98 units | Reconcile quantity |
| Delivery 789 | Acknowledged | Not reported | Wait or escalate after deadline |

Run the [offline agent example](crates/diagonal-store/examples/agents.rs)
with Rust and Cargo. Finance sees two open contracts with one peer.
A late acknowledgement and a correction clear both lists after restart.

```sh
cargo run --locked -p diagonal-store --example agents
```

[Try two authenticated agent sessions](docs/agent-contracts.md#try-two-sessions).
Pending work stays off the diagonal until a deadline passes. An explicit
failure appears as soon as the executor reports it.

Run the [two-process agent demo](docs/agent-adapters.md#run-the-two-process-check)
with Python 3.10+, Node.js 20+ and Rust. A sales agent disconnects after
delegating a request for 100 units. Inventory reports 98. Sales recovers
the discrepancy after reconnecting and sees the later correction.

```sh
cargo build --locked -p diagonal-server
python -B drivers/check_agents.py
```

The goal is to centralize deterministic reconciliation in the database
so that agents can focus on the exceptions. DiagonalDB will not infer
truth from arbitrary natural language, replace a workflow orchestrator,
or guarantee that agreeing agents are correct. A contract must define
the expected outcome, matching rules and authorized reporters.

The existing warehouse and electricity examples below demonstrate the
underlying two-sided invariant with numeric reports. They are evidence
for the foundation, not benchmarks of the proposed agent system.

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
side sends or corrects a report. Autonomous agent coordination is the
strategic direction; the following numeric workflows are supported today.

| Application | What you can do with DiagonalDB |
|---|---|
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
Your application supplies any expected schedule, tolerances and reporter identity.
An operator still decides which report to correct.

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

The following measurements cover the current storage engine and numeric
reconciliation workflows. Multi-agent workloads have a separate plan. The
[AgentBench plan](ROADMAP.md#20g-agentbench-p0-decision-gate) will compare equivalent
agent reconciliation semantics against optimized alternatives before
claiming a competitive advantage.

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

### Single-machine capacity

The [capacity test](docs/capacity.md) loaded **40 million live reports**
in batches of 1,000, edited eight existing pairs and checked every value
after reopening the store. On the test VM the sealed store reopened in
3.13 seconds with a warm operating system cache.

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

- [Pilot, acceptance checks and next experiments](docs/first-steps.md)
- [Pair semantics, measured costs and SQLite control](docs/paired-matrix.md)
- [Electricity replay and single-snapshot reads](docs/phase2-reconciliation.md)
- [Choosing a read path, placing writes and comparing indexed SQL](docs/paired-experiments.md)
- [Sparse storage, concurrency and recovery](docs/phase1-engine.md)
- [Diagonal and banded placement experiments](docs/diagonal-storage.md)
- [Independent lane simulator](docs/phase1f-placement.md)

## License

[Proprietary Software License](LICENSE). Copyright © 2026 Kalin Petrov.
All rights reserved.
