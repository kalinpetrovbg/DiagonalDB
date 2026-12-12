<div align="center">
  <img src="diagonalDB-logo.svg" width="128" alt="DiagonalDB logo"/>
</div>

# DiagonalDB

**A database that knows when your data disagrees.**

DiagonalDB is a new kind of database that builds **two-sided reconciliation**
into the storage engine. Your row holds what you reported. Your column holds
what your partners reported about you. **The diagonal counts how many
partners need your attention.**

Write either side first. One query finds missing replies and conflicting
values. Each correction updates the report, both parties' counts and the
index of differences in one transaction.

Embed the Rust engine in your application or connect through MCP.

[Try it](#try-it) · [Use cases](#when-it-fits) · [Real data](#electricity-interchange) · [Rust API](#rust-api) · [MCP](#mcp-server) · [Benchmarks](#read-and-write-costs)

## Four database models, one logistics network

| Database | Data model | A question an operator can ask |
|---|---|---|
| [PostgreSQL](https://www.postgresql.org/about/) | Relational tables | Which customer orders belong to this shipment? |
| [Apache Cassandra](https://cassandra.apache.org/doc/latest/cassandra/architecture/overview.html) | Distributed wide-column storage | Which tracking events are stored under this shipment ID? |
| [ClickHouse](https://clickhouse.com/docs/get-started/about/intro) | Column-oriented analytics | Which routes had the longest average delivery times last month? |
| **DiagonalDB** | **Paired matrix with a computed diagonal** | **Which partners reported a different quantity, and who has yet to confirm?** |

## Try it

London reports shipping **120 cases** to Paris. Paris records **118**.
Paris also reports sending **70 cases** to Berlin, which has yet to reply.
What should the operator in Paris check?

From the repository root, run the four-warehouse example with stable Rust and Cargo.

```sh
cargo run --locked -p diagonal-bench -- pilot
```

After the first batch, `db.diagonal("Paris")?` gives the operator two items.

| Partner | Paris reports | Partner reports | Next action |
|---|---:|---:|---|
| Berlin | 70 | Missing | Ask Berlin to confirm receipt. |
| London | 118 | 120 | Check the two-case difference against the delivery record. |

Paris corrects 118 to 120. That clears the discrepancy for **both** London
and Paris. Berlin then confirms 70. The pilot uses a temporary directory.
After each batch it reopens the store and checks the results. The expected
sequence of unresolved pair counts is **2 → 1 → 0**.

[Inspect the input CSV](crates/diagonal-bench/data/warehouse.csv) · [Replay your own reports](docs/first-steps.md#prepare-a-first-sample)

## Why the diagonal matters

The same names appear on both axes. **Paris's row** holds its reports.
**Paris's column** holds its partners' reports about Paris. The cell where
they meet, **Paris × Paris**, counts the partners whose reports differ or
are missing on one side. Each unresolved pair contributes one to each end.

![The diagonal counts for London, Paris, Berlin and Athens go from 1, 2, 1, 0 to all zeros after two updates.](docs/img/warehouse.svg)

| Question | Rust query | Result before corrections |
|---|---|---|
| How many partners need attention? | `db.get("Paris", "Paris")?` | 2 |
| What did each side report? | `db.mirror("Paris", "London")?` | 118 and 120 |
| Which partners need attention? | `db.diagonal("Paris")?` | Berlin and London, with missing values marked |
| What did everyone report, including matches? | `db.row_and_column("London")?` | Berlin (40 / 40) and Paris (120 / 118) |

The count is a point lookup. A sparse index tracks the partners to include
in `diagonal`. Each paired query reads both sides at one snapshot, so a
concurrent correction cannot split a pair across two versions.

## When it fits

DiagonalDB works best when each side owns its report, most pairs agree and
operators need an up-to-date list of exceptions throughout the day. In a
[synthetic benchmark](#read-and-write-costs) with **8,192 partners**,
one indexed query returned **all 82 discrepancies** with both values in
**32.70 µs** at the median.

| Application | Two reports about the same fact | What to investigate |
|---|---|---|
| Warehouse transfers | Cases dispatched and received for one shipment | Short delivery or missing receipt |
| Electricity interchange | Two operators' measurements of the same hourly flow | Unequal readings after aligning the signs |
| Intercompany balances | One company's receivable and its partner's payable for the same period and currency | A balance to review before closing the books |
| Network monitoring | Link state observed at each end of a connection | Only one endpoint reports the link as up |

A matrix stores **one current scalar per side per pair**. Agree on the
identifiers, units and period before writing. If two warehouses exchange
several shipments a day, comparing daily totals can hide an error on an
individual shipment. Keep the delivery records if you need that detail.

Comparison is exact and type-sensitive. A stored null differs from an absent
report. If neither side reports, the database has no evidence of a transfer.
Your application supplies any expected schedule, tolerances and audit history.
An operator still decides which report to correct.

## Electricity interchange

The [EIA-930 replay](docs/phase2-reconciliation.md) uses **340 public reports**
of electricity exchanged in one hour. Of 180 pairs, 108 agree, 52 have
unequal measurements and 20 have a report from only one side.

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

## MCP server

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
close. The caller chooses the method.

These timings compare DiagonalDB read paths. The
[SQLite control](docs/paired-matrix.md#baseline-trial-design) uses a
different client and durability settings. The results establish no general
speed advantage over SQL databases.

Physical placement is a separate choice. By default, `(row ID + column ID) mod N`
places both reports on the same storage lane among `N` lanes. The
[placement tests](docs/paired-matrix.md#measurements) found no consistent
winner among diagonal placement, row placement and symmetric hashing.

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
- [Sparse storage, concurrency and recovery](docs/phase1-engine.md)
- [Diagonal and banded placement experiments](docs/diagonal-storage.md)
- [Independent lane simulator](docs/phase1f-placement.md)

## License

[Proprietary Software License](LICENSE). Copyright © 2026 Kalin Petrov.
All rights reserved.
