# Reconciling pairs with a shared axis

Consider a transfer between warehouses. For one reporting period, site A
records 120 cases sent to B. Site B independently records 118 received
from A. A row lets A review its statements. A column lets A review what
its partners reported. The main diagonal tells each site how many partners
still need attention.

DiagonalDB records the discrepancy without deciding which side is right.
The application must use comparable units, names and reporting periods.
The prototype compares one current value per direction. Multiple deliveries
between the same two sites need a shared convention, such as a total for a
specific day in a dedicated matrix.

## Invariant

Let `M[a,b]` be A's statement about B. For each distinct pair, compare the
two optional scalars under exact, type-sensitive equality. The store accepts
null, boolean, signed 64-bit integer, finite double and string. It does not
normalize case, time zones or units. A value of `1` differs from `1.0`.

| A reports | B reports | Contribution to each count |
|---|---|---:|
| absent | absent | 0 |
| 120 | 120 | 0 |
| 120 | 118 | 1 |
| 120 | absent | 1 |
| null | absent | 1 |
| null | null | 0 |

For a name in the shared catalog, `M[a,a]` is the number of distinct peers
`b` whose two statements differ. A single disagreement contributes one to
each endpoint. A zero means all known statements match. Two missing
statements cannot reveal a transfer that neither site recorded.

- `get(a, a)` returns the count, or no cell if the name is unknown.
- `mirror(a, b)` returns `forward = M[a,b]` and `reverse = M[b,a]`.
- `diagonal(a)` returns the differing peers sorted by name and both values
  as of one snapshot. Missing names produce an empty list.
- `row` and `column` include the computed diagonal. `aggregate` excludes
  that counter so it cannot change the measured quantity.
- Setting or removing a diagonal cell rejects the entire transaction.
  A plain table uses independent axes and has no such restriction.

## Commit algorithm

1. Collapse repeated edits to a cell. Lock the lanes for both directions
   and both endpoint counts in ascending lane order.
2. Visit every unordered pair touched by the transaction once. Compare its
   previous state and its final state with both edits applied.
3. On a transition to disagreement, add one to each endpoint and insert
   an index entry for each. On a transition to agreement, subtract one
   and delete both entries. A change from 120 versus 118 to 120 versus
   119 changes only the underlying statement.
4. Sum the deltas per endpoint, initialize counts for new names and write
   absolute counts, index entries and statements as one WAL record.
   [Recovery](phase1-engine.md) replays the record without recomputing
   differences or applying a delta twice.

The [implementation](../crates/diagonal-store/src/store.rs) reserves the top
bit of column IDs for the internal index. A discrepancy for A with B adds
a marker at `(B, high_bit | A)`. Scanning this private column finds the
peers of A. The marker contains no copy of either statement.

## What placement changes

With `N` lanes and IDs shared by both axes, `(a + b) mod N` puts both
directions of a pair on one lane. Index markers follow the corresponding
statement by masking the reserved bit before choosing the lane. Reading
the pair can use one lane lock. The two counts may still live on other
lanes, so an update to one pair can lock up to three lanes. Concurrent
edits involving the same name can contend on its count.

The `PairHash` control also keeps both directions together. With diagonal
placement every run of `N` consecutive partner IDs visits each lane once.
That guarantee concerns the ID sequence. Sparse or correlated accesses
can still concentrate on a subset of lanes.

## Costs

A zero count needs one point lookup. A nonzero count leads to a lookup
of the partner index on each lane, merging any older segments and deletion
markers. The store fetches two values per live difference and sorts the
result. With `k` differences, sorting costs `O(k log k)`. A cold read,
recent corrections or many unmerged tiles can increase the work.

A new disagreement may add two count updates and two index writes to
one user edit. Keeping only a few differences makes the index small.
When nearly every pair differs, writing the extra entries and looking up
both directions for every result can cost more than a scan.

## Measurements

On the 82-difference workload, reading the list with diagonal placement
took **32.70 µs** at the median with the index and **2,681.19 µs** by joining
the row and column in the caller. That is about **82×** lower elapsed time
for this query. The median single-cell commit took **4.50 µs** with the
index versus **2.50 µs** without it.

The index explains most of this result. The indexed by-row layout was
slightly faster at the median (31.80 µs) and the symmetric hash had the
lowest p99 (77.21 µs) among the three indexed layouts. These runs give no
clear winner for physical placement.

With 8,192 differences the diagonal scan beat the indexed read (3.08 ms
versus 3.98 ms) and the indexed store used about 78% more disk space.
A plain matrix is worth considering if most pairs disagree or reads are
rare.

### Full results

Each entry is the median of the corresponding measurement from three full
runs on 2026-12-12. The two Linux containers on the same Docker Desktop
host ran sequentially, with four logical CPUs available and temporary data
inside the containers. The Rust release build used rustc 1.100.1. The
SQLite control used Python 3.14.2 and SQLite 3.40.1. Timing includes
caller code, which differs between Rust and Python. Treat the SQLite
rows as a reference implementation for the same task.

| Differences per row | Placement or store | Query | Read p50 µs | Read p99 µs | Commit p50 µs | Commit p99 µs | Disk bytes |
|---:|---|---|---:|---:|---:|---:|---:|
| 0 | by row | scan | 2296.14 | 6642.82 | 2.40 | 3.30 | 1,556,593 |
| 0 | diagonal | scan | 2747.10 | 4419.16 | 2.70 | 5.00 | 1,556,593 |
| 0 | by row | index | 0.30 | 2.10 | 4.70 | 11.00 | 1,531,720 |
| 0 | pair hash | index | 0.20 | 1.80 | 4.10 | 8.50 | 1,521,904 |
| 0 | diagonal | index | 0.20 | 1.80 | 4.30 | 10.80 | 1,531,720 |
| 0 | SQLite | partial indexes | 8.00 | 28.70 | 43.91 | 170.32 | 4,067,328 |
| 82 | by row | scan | 2005.52 | 3100.74 | 2.60 | 4.20 | 1,556,593 |
| 82 | diagonal | scan | 2681.19 | 3976.73 | 2.50 | 5.30 | 1,556,593 |
| 82 | by row | index | 31.80 | 87.91 | 4.00 | 9.40 | 1,546,416 |
| 82 | pair hash | index | 34.70 | 77.21 | 4.10 | 7.90 | 1,537,051 |
| 82 | diagonal | index | 32.70 | 89.01 | 4.50 | 8.60 | 1,546,416 |
| 82 | SQLite | partial indexes | 54.61 | 137.62 | 32.50 | 86.21 | 4,149,248 |
| 8192 | by row | scan | 2296.95 | 3139.34 | 2.70 | 5.50 | 1,556,593 |
| 8192 | diagonal | scan | 3078.23 | 4724.71 | 2.70 | 5.90 | 1,556,593 |
| 8192 | by row | index | 3223.17 | 4710.65 | 4.20 | 11.10 | 2,778,304 |
| 8192 | pair hash | index | 4449.48 | 8567.42 | 4.30 | 10.00 | 2,749,647 |
| 8192 | diagonal | index | 3982.95 | 7313.42 | 4.30 | 9.70 | 2,778,304 |
| 8192 | SQLite | partial indexes | 6015.83 | 24665.10 | 51.30 | 126.41 | 12,021,760 |

## Reproduce the measurements

```sh
cargo run --release --locked -p diagonal-bench -- paired
python crates/diagonal-bench/sqlite_paired.py
```

Pass `--quick` at the end of both commands for a smaller workload.

- The [Rust benchmark](../crates/diagonal-bench/src/paired.rs) loads 24
  rows with 8,192 common peers each. Each of the 196,608 pairs has two
  integer statements. Three data sets have 0, 82 and 8,192 differences
  per queried row. An edit changes one direction and the next edit restores
  it. No writers run during the read phase.
- A plain scan joins the results of `row` and `column` by peer in the
  caller. Indexed reads use `diagonal`. Each indexed configuration is
  checked against a complete scan of the same matrix before and after the
  write phase. The assertions compare ordered peers and both values.
- The [SQLite control](../crates/diagonal-bench/sqlite_paired.py) stores one
  row per canonical pair with both integers and two covering
  [partial indexes](https://www.sqlite.org/partialindex.html) for unequal
  pairs. The query checks both directions, orders by peer and returns both
  values. The script verifies that the planner uses both indexes. This
  control covers the populated integer workload only. It has no separate
  materialized count and no missing or explicitly null inputs.
- Each configuration warms up after reopening, then measures 384 reads and
  3,072 single-cell commits. The disk size is measured after sealing or
  closing the initial database and before the update phase. The plain
  store has two name dictionaries. Shared axes can save enough space to
  offset a small discrepancy index.
- DiagonalDB uses eight lanes and `Durability::Write`. SQLite uses
  [WAL with synchronous NORMAL](https://www.sqlite.org/pragma.html#pragma_synchronous)
  and disables automatic checkpoints during timing. The Rust benchmark
  calls the engine directly. The Python control includes SQLite bindings
  and conversion of result rows to Python objects. Storage, durability
  and caller overhead differ, so these numbers describe the two example
  programs. Use the same-engine comparisons to evaluate indexing and
  placement separately.
