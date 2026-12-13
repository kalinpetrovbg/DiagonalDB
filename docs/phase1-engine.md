# The sparse matrix engine

[Documentation](README.md) · [Matrix API](paired-matrix.md) · [Recovery](process-recovery.md)

The [DiagonalDB](../README.md) storage engine manages sparse matrices in Rust.
Open a directory once and share the resulting `Store` across threads.
Running two writers in different processes against one directory is unsupported.

## Where the application state lives

The paired store is the storage layer for two higher-level Rust APIs.
The [exchange book](exchanges.md) keeps a revision history per delivery.
The [agent book](agent-contracts.md) records registrations, contracts,
deadlines, permissions and retry receipts in a separate `agents-v1`
store. Each accepted agent change commits the journal record and the
affected matrix entries in the same transaction.

Open each book through its API and give it a dedicated directory. A raw
matrix does not interpret contract IDs, identities or deadlines. See
[agent history](agent-history.md) for what replay reconstructs and
which upgrades affect the journal.

## Names and cells

`Store::open` creates a table with separate row and column dictionaries.
`Store::open_paired` uses one dictionary for both axes. Both store one scalar
per occupied coordinate. A name such as `a.b` is a literal string. Editing it
has no effect on a column named `a`. IDs are assigned on first use and
persisted in the catalog and write-ahead log.

| Operation | Meaning |
|---|---|
| `Tx::set(row, col, value)` | Write a scalar or replace the previous statement |
| `Tx::remove(row, col)` | Delete a statement |
| `Store::commit(tx)` | Publish all edits together, keeping the final edit to each cell |
| `get(row, col)` | Read one cell, distinguishing absence and explicit null |
| `row(name)` | Read all live public cells in one row |
| `column(name)` | Read all live public cells in one column, ordered by row ID |
| `aggregate(name)` | Count, sum, minimum, maximum and mean of numeric statements |
| `mirror(a, b)` | Read both directions of a pair of distinct names |
| `diagonal(name)` | List differing peers in name order with both statements |
| `row_and_column(name)` | Return a map of all peers to their two optional statements |
| `scan_differences(name)` | Compute the sorted differences directly from the two axes |
| `verify_diagonal(name)` | Return the differences after checking the stored count and index against both axes |

The last five operations require a [paired matrix](paired-matrix.md). Its
read-only diagonal is visible in point, row and column reads. Numeric
aggregation excludes that count. Private index entries never appear in
`row`, `column` or `cell_ids`. The physical count in `stats().cells()`
includes index entries, tombstones and copies in separate tiles.

Each read uses its own snapshot. The five paired operations keep a single
snapshot registered until both directions have been read. Two separate
calls to `row` and `column` can observe different commits.

`row_and_column` joins the live row and column by numeric peer ID, omits
the diagonal and returns a `BTreeMap<String, Mirror>` ordered by peer name.
An absent statement is `None` and an explicit null is `Some(Value::Null)`.
`scan_differences` uses the same join, discards matches before looking up
names and sorts the remaining peers. Neither uses the index to select peers.
For unknown names, both return empty collections. `verify_diagonal` also
reads the index when the stored count is zero. It reports `Error::Corrupt`
if the count or ordered list disagrees with the scan. See the
[correctness tests and measurements](phase2-reconciliation.md).

## Placement

The default is eight lanes and `Placement::Diagonal`. For `N` lanes and
numeric IDs `r` and `c`, the store offers four placements.

| Placement | Lane | Candidate lanes for a row |
|---|---|---|
| `Diagonal` | `(r + c) mod N` | N |
| `ByRow` | `r mod N` | 1 |
| `Banded(k)` | `(r + (c mod k) × (N / k)) mod N` | k, a divisor of N |
| `PairHash` | Hash of the ordered tuple `(min(r,c), max(r,c))` modulo N | N |

See the [layout experiments](diagonal-storage.md) for the cost of contacting
several lanes. The engine is local. Each lane has its own lock, memory table,
immutable tiles and executor for parallel work such as column aggregation.

## Concurrent reads and writes

1. Commits validate the whole batch before interning names. Existing names
   allow a shared catalog lock. New names require an exclusive lock.
2. Writers lock the affected lanes in ascending order. In paired mode that
   includes the reverse cells and the counters at both endpoints. In
   `Write` mode, paired commits needing two to four lanes first try to
   acquire the entire set, releasing any partial set before retrying.
   After a bounded number of attempts the writer blocks in the same order.
   The store holds all guards before it compares each unordered pair
   against the newest state, including writes still awaiting publication.
3. The write-ahead log (WAL) assigns the commit a record number. All cells in
   the batch get that timestamp. For a given cell the version order and log
   order agree.
4. A visibility clock advances past consecutive completed records. A successful
   commit waits for the clock to reach its timestamp and for the selected
   durability level. Readers register a snapshot and see the newest version
   at or before it across lanes.

A writer retains versions needed by registered readers. A read copies recent
cells under a lane lock and can then traverse immutable tile segments. The
[reader registry](../crates/diagonal-store/src/snapshot.rs) publishes a
conservative lower bound during registration so pruning cannot race a reader.

## Files and recovery

```text
data/
├── MANIFEST
├── catalog-0000000012.bin
├── wal-0000000002.log
├── lane-000/tile-0000000012.dt
├── lane-001/tile-0000000012.dt
└── ...
```

- `Durability::Sync`, the default, synchronizes the WAL before returning.
  `Write` hands it to the operating system. `Buffer` can retain recent
  commits in process memory until a block fills, a flush, a seal or shutdown.
- Group writes can cover multiple transactions. In `Write` mode a waiting
  thread briefly yields before sleeping, rechecking its own record's end
  position and any log failure each time. The
  [contention measurements](commit-contention.md) cover this mode.
- A seal briefly stops commits, freezes the active memory tables and rotates
  the WAL. New commits proceed while executors write tiles. A tile uses
  sorted column segments and builds a row index when loaded.
- The manifest records the mode, placement, lane count, catalog and active
  tiles. Once it is published and readers older than the cut have finished,
  the new tiles replace the frozen memory tables. Older log files can be
  deleted. Compaction merges immutable tiles and discards obsolete copies.
- Reopening loads the manifest, catalog and listed tiles, then replays
  remaining WAL files in order. A torn last record is truncated. Replaying a
  record already covered by a seal is safe because it contains absolute cell
  values and tombstones, including the paired counts and index entries.

## Compatibility

This version uses `DGM2` manifests and `DGC2` catalogs. Opening a `DGM1`
directory returns an error before replay or cleanup. Use its original
version to read existing data and a fresh directory for this version.
There is no automatic conversion. Reopening a new directory uses the
persisted placement and lane count. Opening it with the other axis mode
returns an error.

## Verification

```sh
cargo test --locked --workspace
cargo run --release --locked -p diagonal-bench -- engine --quick
cargo run --release --locked -p diagonal-bench -- hot --quick
```

[Storage tests](../crates/diagonal-store/tests/store.rs) compare randomized
edits with an independent model through seals, compaction and recovery.
[Concurrency tests](../crates/diagonal-store/tests/concurrent.rs) exercise
multi-lane snapshots, overlapping writes and seals during traffic.
The [process recovery test](process-recovery.md) stops a dedicated child
at eight checkpoints and checks that every acknowledged batch survives.
