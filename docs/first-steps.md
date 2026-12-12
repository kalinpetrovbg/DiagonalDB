# First steps with a paired matrix

The first application is a daily count of cases transferred between sites.
One side records dispatch and the other records receipt. The pilot measures
whether the two independently reported numbers agree. Inspection and
correction stay with the sites.

[Concept and measurements](paired-matrix.md) · [Next experiments](#next-experiments)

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
| 1 | 2 | Ruse / Varna reports missing / 70. Sofia / Varna reports 120 / 118. |
| 2 | 1 | The discrepancy between Sofia and Varna has cleared at both endpoints. |
| 3 | 0 | All four counts are zero after Ruse confirms receipt. |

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
1,Sofia,Varna,120
1,Varna,Sofia,118
2,Varna,Sofia,120
```

Batch 1 reports a difference of two cases. Batch 2 clears it when Varna
corrects its own count. Sofia's statement stays at 120 throughout.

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
cargo run --release --locked -p diagonal-bench -- paired --quick
cargo run --release --locked -p diagonal-bench -- density --quick
python docs/figures.py --check
```

The final command uses Python 3.10+ and the standard library. The quick
runs check correctness on small inputs. Use the [full protocol](paired-matrix.md#reproduce-the-measurements)
for timing. The committed [baseline](data/paired.csv) and [density](data/density.csv)
files are historical measurements. Save new runs separately with the
commit, hardware, runtime, configuration and date.

## Next experiments

The items below are proposed work. The sample replay and the first density
sweep are already runnable. No automatic query switch is enabled.

### 1. Validate the workload on real reports

- Replay a de-identified sample including a correction, a late report, a
  duplicate and a genuine disagreement. Re-run it with the two sides
  arriving in reverse order while preserving each side's edit order.
- Capture the distribution of peers per site, differences per site, reads
  per write and the peak number of writers touching a single site.
- **Acceptance** requires exact pair and value agreement with an independent
  reconciliation after each batch, and identical final results for both
  arrival orders. If a pair has multiple independent transfers in one
  period, establish the matching key before using the result operationally.

### 2. Compare two reads at one snapshot

- In [store.rs](../crates/diagonal-store/src/store.rs), prototype an internal
  scan that takes a single snapshot for both axes. Skip the main diagonal
  and internal columns. Return the same sorted `Difference` records as
  `diagonal`. Keep the existing indexed path available for comparison.
- Extend [storage tests](../crates/diagonal-store/tests/store.rs) with
  randomized edits, both directions in one commit, missing values, nulls,
  seals, compaction and reopen. Exercise concurrent corrections in
  [concurrency tests](../crates/diagonal-store/tests/concurrent.rs).
- **Acceptance** requires matching records at the same timestamp and no
  partial transactions under concurrency. Compare the two implementations
  against an independent map. The two-call benchmark scan cannot provide
  this guarantee while other threads write.

### 3. Decide whether automatic selection is worthwhile

- Extend [the density benchmark](../crates/diagonal-bench/src/paired.rs)
  with the single-snapshot scan. Compare rows with 128, 2,048 and 8,192
  partners. Densely sample 65–100% disagreement. Repeat after corrections
  and before compaction as well as after sealing.
- Measure p50 and p99 for both paths, with the same durability and answers.
  Compare a candidate rule against always using the index on held-out
  workloads. Include the cost of obtaining the row size. The existing
  counter supplies the number of differences. Total peer count needs a separate calculation.
- Enable automatic selection only if the held-out results
  show a repeatable improvement for dense reads without a measurable
  regression in the common sparse case. Otherwise retain explicit paths.

### 4. Test the physical diagonal independently

Keep reconciliation enabled for every placement. Compare `Diagonal`,
`PairHash` and `ByRow` on the same updates with independent, strided and
single-hot-site access. Vary writer count and the number of lanes. Include
odd and even lane counts. Record throughput, commit p99, read p99 and the
busiest lane's share of work. Publish the per-run results including losses.
A claim about placement needs a repeatable gain over the other indexed
layouts on the target workload.

## Scope of the prototype

The pilot uses synthetic data. It does not authenticate a reporter, judge
which quantity is correct, retain a business audit trail, or infer a missing
transfer when neither site reported it. One process should own a directory.
Existing DGM1 data requires its original reader. Use a fresh directory for
a persistent DGM2 matrix.
