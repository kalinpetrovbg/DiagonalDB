<div align="center">
  <img src="diagonalDB-logo.svg" width="144" alt="DiagonalDB logo"/>
</div>

# DiagonalDB

[Paired matrices](docs/paired-matrix.md) · [Measurements](docs/paired-matrix.md#measurements) · [First steps](docs/first-steps.md)

**Which pairs disagree, and what did each side say?**

DiagonalDB is an embedded Rust prototype for comparing independent statements
about the same pair. A row is what someone reported. A column is what others
reported about them. The database keeps a count of unresolved differences
on the main diagonal.

## A meeting schedule

Each person reports one meeting time per partner for the day. A dash means
there is no statement.

| Reported by ↓ / about → | Ivan | Anna | Stefan |
|---|---:|---:|---:|
| **Ivan** | **1** | 14:00 | 09:00 |
| **Anna** | 15:00 | **2** | 16:00 |
| **Stefan** | 09:00 | — | **1** |

Ivan and Stefan agree. Ivan and Anna give different times. Anna has also
reported a meeting that Stefan has yet to confirm. The **2** at Anna–Anna
counts both cases. When Ivan changes his time to 15:00, one commit changes
his count to **0** and Anna's to **1**. Neither statement overwrites the other.

Before that correction, the same data answers six questions about Anna.

| Query | Result |
|---|---|
| `get("Anna", "Anna")` | Two unresolved pairs |
| `mirror("Anna", "Ivan")` | Anna reported 15:00 and Ivan reported 14:00 |
| `diagonal("Anna")` | Ivan with both times, and Stefan with 16:00 and a missing reply |
| `row("Anna")` | Anna's reports about Ivan and Stefan, plus her count |
| `column("Anna")` | Ivan's report about Anna and her count. Stefan has no entry yet. |
| `row_and_column("Anna")` | All partners with Anna's report and their reply side by side, as of one commit boundary |

The same pattern can compare quantities shipped and received between sites,
or the link states reported by two network endpoints. It works best when
the application frequently asks what still needs attention and most pairs
agree. One matrix stores **one current statement per direction per pair**.

## Try it with four warehouses

Two reports disagree on the number of cases. Another report lacks a reply.
Each warehouse can correct its own number without editing its partner's row.

![Two reported issues among four warehouses disappear after two corrections](docs/img/warehouse.svg)

```sh
cargo run --locked -p diagonal-bench -- pilot
```

The [sample](crates/diagonal-bench/data/warehouse.csv) runs in a fresh temporary
directory. After each batch the pilot seals the store, reopens it and checks
the index against a full comparison. The expected unresolved pair counts
are **2 → 1 → 0**. [Replay your own reports](docs/first-steps.md).

## Reconcile a published hour of electricity flows

```sh
cargo run --release --locked -p diagonal-bench -- interchange
```

The [EIA-930 replay](docs/phase2-reconciliation.md) checks 340 signed reports
from one hour. Of 180 pairs, 108 agree, 52 report different flows and 20
have only one report in this sample. The command checks every pair against
an independent map in three submission orders. A separate simulation tests
a late report, a duplicate and a correction. Both runs work offline.

## Rust API

```rust
use diagonal_store::{Options, Store, Tx, Value};

fn main() -> diagonal_store::Result<()> {
    let db = Store::open_paired("meetings-day-1", Options::default())?;
    let mut tx = Tx::new();
    tx.set("Ivan", "Anna", "14:00")
        .set("Anna", "Ivan", "15:00")
        .set("Ivan", "Stefan", "09:00")
        .set("Stefan", "Ivan", "09:00")
        .set("Anna", "Stefan", "16:00");
    db.commit(tx)?;

    assert_eq!(db.get("Anna", "Anna")?, Some(Value::Int(2)));
    let pairs = db.row_and_column("Anna")?;
    assert_eq!(pairs["Stefan"].reverse, None);
    for d in db.diagonal("Anna")? {
        println!("{}  {:?} / {:?}", d.peer, d.values.forward, d.values.reverse);
    }

    let mut fix = Tx::new();
    fix.set("Ivan", "Anna", "15:00");
    db.commit(fix)?;
    assert_eq!(db.get("Ivan", "Ivan")?, Some(Value::Int(0)));
    assert_eq!(db.diagonal("Anna")?[0].peer, "Stefan");
    Ok(())
}
```

`mirror(a, b)` reads both directions at one snapshot. `row_and_column(a)`
does the same for every peer, including agreements. `diagonal(a)` lists
only unequal or one-sided statements via the index. `scan_differences(a)`
computes that list from the base cells. `verify_diagonal(a)` checks the
count and index against a scan at the same snapshot.
The store maintains the counters and the peer index in the same commit
as the original edits. The application decides which statement to correct.

`Store::open` provides a plain sparse table with independent axes and a
writable diagonal. Both modes use literal names and scalar cells. A stored
null differs from an absent cell.

**Format change.** Use a fresh directory. Version `DGM2` rejects older
`DGM1` stores. Read existing data with the version that created it. This
prototype has no automatic migration.

## Why the diagonal matters

The logical diagonal makes the discrepancy count a point lookup. A sparse
index records which partners disagree. Listing those partners avoids
rebuilding a full row and column on each request. Keeping that index costs
extra writes and space, especially when many pairs disagree.

The physical layout is a separate choice. By default `(r + c) mod N` puts
`(a, b)` and `(b, a)` on one lane and spreads consecutive partners across
lanes. A symmetric hash can also keep both directions together. The
[benchmark and its controls](docs/paired-matrix.md) separate the effects of
placement and indexing.

## Where the index pays off

![Times and sealed sizes for two different levels of disagreement](docs/img/paired-costs.svg)

With 82 differences among 8,192 partners, indexed reads took 32.70 µs and
the plain scan took 2,681.19 µs. Single-cell commits rose from 2.50 to
4.50 µs. The plain scan won when all pairs differed. These are medians
from a synthetic workload comparing two paths in DiagonalDB. The
[density experiment](docs/paired-matrix.md#when-does-a-scan-win) includes
eight points between full agreement and full disagreement. A
[second experiment](docs/phase2-reconciliation.md#read-costs) measures
the single-snapshot scan on the same paired store as the index.

## Run locally

The Rust workspace uses only local crates and the standard library.

```sh
cargo test --locked --workspace
cargo run --release --locked -p diagonal-bench -- paired --quick
cargo run --release --locked -p diagonal-mcp -- --data meetings-mcp
```

The last command starts the MCP server over standard input and output.
It accepts one JSON-RPC message per line. For example, send these two
messages to record a pair and inspect the difference.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"write","arguments":{"ops":[{"op":"set","row":"Ivan","column":"Anna","value":"14:00"},{"op":"set","row":"Anna","column":"Ivan","value":"15:00"}]}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"diagonal","arguments":{"row":"Anna"}}}
```

Both modes offer `get`, `row`, `column`, `write`, `aggregate` and `stats`.
Paired mode is the default. It adds `mirror`, `row_and_column` and
`diagonal`. Set `method` on `diagonal` to `index` (default), `scan` or
`verify`. Both peer lists accept `limit` (default 100). The limit truncates
the reply and leaves the total count intact. See the
[tool schemas](crates/diagonal-mcp/src/tools.json). Pass `--plain` for a
plain table and use distinct directories for the two modes.

### Docker

```sh
docker build -t diagonaldb-mcp .
docker run -i --rm -v diagonaldb-paired:/data diagonaldb-mcp
```

## Design notes

- [Pilot, acceptance checks and next experiments](docs/first-steps.md)
- [Electricity interchange replay and single-snapshot reads](docs/phase2-reconciliation.md)
- [Pair semantics, measured costs and SQLite control](docs/paired-matrix.md)
- [Sparse storage, concurrency and recovery](docs/phase1-engine.md)
- [Diagonal and banded placement experiments](docs/diagonal-storage.md)
- [Independent lane simulator](docs/phase1f-placement.md)

## License

[Proprietary Software License](LICENSE). Copyright © 2026 Kalin Petrov.
All rights reserved.
