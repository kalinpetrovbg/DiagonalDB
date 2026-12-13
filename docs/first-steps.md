# First steps with a paired matrix

The first application is a daily count of cases transferred between sites.
One side records dispatch and the other records receipt. The pilot measures
whether the two independently reported numbers agree. Inspection and
correction stay with the sites.

[Concept and measurements](paired-matrix.md) · [EIA-930 replay](phase2-reconciliation.md) · [Next experiments](#next-experiments)

## Run the pilot

From the repository root, use a recent stable Rust toolchain with Cargo.
The commands below were tested with Rust 1.100.1. The workspace has no
external Rust dependencies.

```sh
cargo run --locked -p diagonal-bench -- pilot
cargo run --locked -p diagonal-bench -- pilot crates/diagonal-bench/data/warehouse.csv
```

The first command embeds the [fixture](../crates/diagonal-bench/data/warehouse.csv).
The second reads a file from disk. Both create their own temporary directory
and remove it on normal exit. They leave the source file untouched. Each batch
is one transaction. The [runner](../crates/diagonal-bench/src/pilot.rs) seals
and reopens the store, compares the index with a complete row and column join,
and checks the count at each endpoint. Each unresolved pair prints once in
name order. Its numbers follow the same order as its names.

| Batch | Expected unresolved pairs | What to check |
|---|---:|---|
| 1 | 2 | Berlin / Paris reports missing / 70. London / Paris reports 120 / 118. |
| 2 | 1 | The discrepancy between London and Paris has cleared at both endpoints. |
| 3 | 0 | All four counts are zero after Berlin confirms receipt. |

An unresolved pair is a business result. Invalid input or a mismatch
between the index and the scan makes the command fail. The runner is
intended for small, single-threaded replays. It loads the file into memory
and performs full checks after every batch.

## Prepare a first sample

Choose one date, one product, one unit and one direction of movement per
unordered pair. Use the same identifier at both ends. Agree when reports
are due. A late report and a missing report look identical until the second
side writes. Use a separate input for another period.

Start with these three lines in a local file named `reports.csv`.

```csv
batch,reporter,peer,cases
1,Site-A,Site-B,20
2,Site-B,Site-A,20
```

```sh
cargo run --locked -p diagonal-bench -- pilot reports.csv
```

This sample goes from one unresolved pair to zero when Site-B replies.
To test a correction to an existing report, replace the file contents
with the following sample and run the same command again.

```csv
batch,reporter,peer,cases
1,London,Paris,120
1,Paris,London,118
2,Paris,London,120
```

Batch 1 reports a difference of two cases. Batch 2 clears it when Paris
corrects its own count. London's statement stays at 120 throughout.

| Field | Rule |
|---|---|
| `batch` | Positive 32-bit unsigned integer, nondecreasing. All rows with this number commit together. |
| `reporter` | Nonempty site name. It selects the row that owns the report. |
| `peer` | A different site name. It selects the column. |
| `cases` | Absolute quantity from 0 to 9,223,372,036,854,775,807. A missing report is an omitted row. Zero is a reported quantity. |

Use the exact header, UTF-8, four comma-separated fields and no quotes,
embedded commas or blank lines. Field edges are trimmed. Site names are
case sensitive. Corrections replace a previous number. Within a batch the
last report for a coordinate wins. This runner accepts integer reports
only. Use the [Rust API](phase1-engine.md) for removal or explicit null.

Record the number of reports, unique pairs, one-sided pairs, unequal
quantities and outstanding pairs after each batch. Independently reconcile
a small sample from the original reports. Compare the **names and values**
with the printed differences. Check the names of expected routes separately
to find transfers missing from both systems.

## Reproduce the engineering checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p diagonal-store --example deliveries
cargo run --release --locked -p diagonal-bench -- paired --quick
cargo run --release --locked -p diagonal-bench -- density --quick
cargo run --release --locked -p diagonal-bench -- density --snapshot --quick
cargo run --release --locked -p diagonal-bench -- density --policy --quick
cargo run --release --locked -p diagonal-bench -- paired-placement --quick
cargo run --release --locked -p diagonal-bench -- paired-placement --contention --quick
cargo run --release --locked -p diagonal-bench -- paired-sync --quick
cargo run --release --locked -p diagonal-bench -- interchange
python docs/figures.py --check
python docs/check_experiments.py --check
python docs/check_contention.py --check
python docs/check_pressure.py --check
python docs/check_sync.py --check
python docs/check_groups.py --check
python docs/check_capacity.py --check
python docs/check_operator.py --check
```

The final eight commands use Python 3.10+ and the standard library. The quick
runs check correctness on small inputs. Use the [full protocol](paired-matrix.md#reproduce-the-measurements)
for timing. The committed [baseline](data/paired.csv), [density](data/density.csv)
and [single-snapshot](data/snapshot-density.csv) files are historical
measurements. Save new runs separately with the commit, hardware, runtime,
configuration and date.

## Next experiments

The [project roadmap](../ROADMAP.md) tracks all four phases and their
acceptance criteria. This guide covers the first eleven experiments.

### 1. Validate the workload on real reports

The [public replay](phase2-reconciliation.md#published-reports) checks
340 EIA-930 statements against an independent map. The original reports
and a separate simulation of a late arrival, correction and duplicate
converge in all three orders. A live deployment still needs an application
trace to measure its own read frequency, edit history and writer overlap.
For multiple independent transfers per pair and period, agree on a
matching key before applying this model.

### 2. Compare two reads at one snapshot

The [engine](phase1-engine.md#names-and-cells) now supports a native scan
and a diagnostic that checks the index and count at one commit boundary.
[Storage tests](../crates/diagonal-store/tests/store.rs) check both paths
against an independent matrix. [Concurrency tests](../crates/diagonal-store/tests/concurrent.rs)
exercise simultaneous edits and seals. The [first measurements](phase2-reconciliation.md#read-costs)
cover 8,192 partners per hub. Selection remains explicit.

### 3. Decide whether automatic selection is worthwhile

The [held-out trials](paired-experiments.md#read-policy) cover 4 to
8,192 peers after corrections, sealing and compaction. The candidate
uses the count and an upper bound on row size. It passed the sparse
test and missed the dense target in every storage state. Keep the
index as the default and the scan available to callers.

### 4. Test the physical diagonal independently

The [mixed runs](paired-experiments.md#lane-placement) keep reconciliation
enabled for all three layouts. With a stride of eight and eight lanes,
`Diagonal` won all trials with two writers and `PairHash` won all trials
with four. `ByRow` had the highest median throughput in 12 of 18 cases.
Use the target workload to choose an alternative placement.

### 5. Compare against indexed SQL

The [SQL controls](paired-experiments.md#indexed-sql-comparisons) use
PostgreSQL and SQLite with two partial indexes. All three programs returned
the expected ordered answers for zero, 82 and 8,192 differences. The same
report includes the client, commit and storage costs for each configuration.

### 6. Measure the cost of contention

The [contention study](commit-contention.md) isolated the cost of acquiring
lanes and waiting for group log writes. Bounded retries in `Write` mode
improved throughput in all 108 comparisons with four writers. The mixed
workload reached a median of 325,101 commits/s, up from 59,386. With one
writer some individual trials lost throughput. The report includes the
stage timings, timer overhead and individual results.

### 7. Check the cost of retries under CPU pressure

The [CPU pressure study](cpu-pressure.md) replayed matching edits with
four writers on one, two and four logical CPUs. On two CPUs the current
version improved `Write` throughput in 11 of 12 comparisons and used less
CPU per commit in nine. The default `Sync` mode showed no consistent gain.

### 8. Explain slow synchronized commits

The [synchronized commit study](sync-commits.md) counts records per
`sync_data` call and separates waiting, writing and synchronization.
It compares median and p99 latency with one and four writers, repeats
each workload without internal timers and checks the synchronized log
position for every profiled commit. The [step 9 decision](../ROADMAP.md#9-act-on-the-measurements)
records the result of testing larger groups.

### 9. Try larger groups

The [grouping experiment](sync-groups.md) compares a 100 µs window
after a contended wait with two unchanged runs per workload. Its
decision rule accounts for the variation between the control runs.
The separate profiling runs count synchronized records and calls.

### 10. Recover interrupted writes and maintenance

The [process test](process-recovery.md) checks recovery after stopping
a dedicated child during writes, seals and compaction. Each case verifies
the recorded acknowledgements and both endpoints before writing again.

### 11. Measure single-machine capacity

The [capacity test](capacity.md) separates bulk loading from corrections
to existing pairs. It records process memory, files, tail latency and
reopen time. Every published size passes a full check after reopening.

## What the pilots cover

The warehouse pilot uses synthetic data. The interchange pilot uses one
published hour with a separate simulated edit history. Neither pilot can
authenticate a reporter, decide which quantity is correct, retain a business
audit trail or infer a transfer when neither site reported it.
One process should own a directory.
Existing DGM1 data requires its original reader. Use a fresh directory for
a persistent DGM2 matrix.
