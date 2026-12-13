# Reconciling electricity reports at one snapshot

[Documentation](README.md) · [Exchange book](exchanges.md) · [Operator comparison](operator-workflow.md)

**An hour of published electricity data contains 180 pairs.** For 108 pairs
the two reports agree after accounting for direction. For 52 pairs the
numbers differ. The other 20 have only one report in this extract. The
diagonal counts the latter two groups, so each endpoint can find its
outstanding comparisons without losing either statement.

```sh
cargo run --release --locked -p diagonal-bench -- interchange
```

The [runner](../crates/diagonal-bench/src/interchange.rs) embeds a
[fixed sample](../crates/diagonal-bench/data/interchange.csv) and uses a
fresh temporary directory per replay. It needs no network or API key.
The separate [read benchmark](#read-costs) uses larger synthetic matrices
to study how query cost changes with the number of differing peers.

## Published reports

The source is the U.S. Energy Information Administration's
[Form EIA-930 interchange data](https://www.eia.gov/electricity/930-content/about.html).
The [API query](https://api.eia.gov/v2/electricity/rto/interchange-data/data/?api_key=DEMO_KEY&frequency=hourly&data%5B0%5D=value&start=2024-01-17T14&end=2024-01-17T14&length=5000)
selects the single hourly period `2024-01-17T14`. This extract has 340
directed statements, 75 reporting codes and 85 distinct endpoint codes.
The matching key is the **hour and unordered pair of balancing authorities**.
Each side supplies one signed net flow in megawatthours (MWh). Use
a separate matrix for another hour. Individual transfers cannot be
reconstructed from net totals.

EIA uses a positive sign for a net outflow and a negative sign for a net
inflow. To compare the two measurements, use the smaller code's perspective
for both. Keep the smaller code's reported sign and reverse the larger
code's sign. Taking absolute values would lose evidence of opposite flow
directions. The preparation script replaces sorted source codes with
`P001` through `P085`. These labels are reproducible from the public data.

| Pair | Smaller code reports (MWh) | Larger code reports (MWh) | Stored statements (MWh) | Result |
|---|---:|---:|---:|---|
| P001 / P067 | −142 | +142 | −142 and −142 | Agree |
| P001 / P045 | −152 | +157 | −152 and −157 | Differ by 5 MWh |

The second pair adds one to both `P001` and `P045` on the diagonal. Across
the matrix the counts sum to **144**, twice the **72** outstanding pairs.
A one-sided report means only that the reverse entry is absent in this
hour's extract. A discrepancy alone cannot tell us which report is correct.

### Reproduce the input

The optional [preparation script](../crates/diagonal-bench/prepare_interchange.py)
uses the Python standard library. The first command checks the live EIA
response against the packaged CSV. The second accepts a saved response
from the same query for an offline check.

```sh
python crates/diagonal-bench/prepare_interchange.py --check
python crates/diagonal-bench/prepare_interchange.py --source eia-response.json --check
```

The script rejects a partial page, duplicate directed pairs, self-pairs,
noninteger values, unexpected units or a different period. Without `--check`
it prints the normalized CSV to standard output. Review source revisions
before replacing the fixture. The sample's SHA-256 with UTF-8 and LF line
endings is `57135b653406b123661f30e6937ec39f9eb9f09c5e90c89c357b41a758cd613b`.

## Arrival order and edits

Each report commits separately. We replay the data by reporter in ascending
order, in descending order and with four concurrent writers. Each reporter
belongs to one writer and its edits retain their original order. After every
batch an independent map of directed reports supplies the expected values
for both directions, including agreements and missing replies. For every
site the runner checks the full peer map, the sorted differences and the
stored count. It repeats these checks after sealing, compacting and reopening.

The source provides one published state. To test edits, a second replay
uses three otherwise matching pairs. It holds back one report, increases
a different report by 1 MWh and repeats a third report unchanged. The next
batch supplies the late report and corrects the altered value. These events
are simulated. No published value is changed in the original sample.

| Replay | Batch | Writes | Agree | Unequal | One-sided | Outstanding |
|---|---:|---:|---:|---:|---:|---:|
| Published hour | 1 | 340 | 108 | 52 | 20 | 72 |
| Simulation with edits | 1 | 340 | 106 | 53 | 21 | 74 |
| Simulation after corrections | 2 | 2 | 108 | 52 | 20 | 72 |

All three submission orders produced exactly these results. The duplicate
left the pair count unchanged. The last batch restored every original
value. The final distribution across 85 sites uses nearest-rank percentiles.

| Per site | Median | p95 | Maximum |
|---|---:|---:|---:|
| Peers with at least one report | 4 | 9 | 18 |
| Differing or one-sided peers | 1 | 5 | 9 |

The checks make two logical queries per site before and after reopening,
or 340 reads per batch. That gives 1 read per write in the first batches
and 170 in the two-write correction batch. In the recorded concurrent
replay, up to three commit calls overlapped at a single site for the
published hour. This measure includes lock waits and varies with scheduling.
The read frequency and writer overlap describe the test harness. Measuring
production traffic would require an application trace.

## Reading both axes

For a pair `(A, B)`, `forward` is the report in `(A, B)` and `reverse`
is the report in `(B, A)`. An absent report differs from an explicit null.
All four operations below use one registered snapshot per call.

| Rust operation | MCP tool and arguments | Result |
|---|---|---|
| `row_and_column("A")` | `row_and_column` with `{"row":"A"}` | Every peer with either report, including matches |
| `diagonal("A")` | `diagonal` with `{"row":"A"}` | Differing peers from the index |
| `scan_differences("A")` | `diagonal` with `{"row":"A","method":"scan"}` | Differences recomputed from base cells |
| `verify_diagonal("A")` | `diagonal` with `{"row":"A","method":"verify"}` | Verified differences or an error |

A correction can commit between separate `row` and `column` calls. The
[native join](../crates/diagonal-store/src/store.rs) reads the row and
column at one timestamp. It ignores the diagonal and private markers.
It matches numeric IDs, retains one-sided statements and sorts the results
by peer name. Verification checks the index even when the count is zero.
It never repairs a discrepancy automatically.

[Randomized tests](../crates/diagonal-store/tests/store.rs) compare four
placements with an independent matrix through edits, deletes, seals,
compaction and reopen. A [concurrent test](../crates/diagonal-store/tests/concurrent.rs)
changes 24 pairs together, alternating all matches and all differences.
Each read must see a complete generation. A separate unit test injects an
incorrect zero and a stale marker into a temporary store to check detection.

## Read costs

```sh
cargo run --release --locked -p diagonal-bench -- density --snapshot
python docs/figures.py --check
```

![Three methods on the same matrix. The index leads at 50% disagreement, the native scan leads at 75% and the two are close at 90%.](img/snapshot-density.svg)

The chart shows the median of three trial p50s. The table gives selected
p50 and p99 results in **milliseconds**, each aggregated across trials
separately. The [90 recorded rows](data/snapshot-density.csv) use microseconds.

| Differing peers | Index p50 | Scan p50 | Index p99 | Scan p99 |
|---:|---:|---:|---:|---:|
| 82 (1%) | 0.061 | 1.435 | 0.181 | 2.536 |
| 4,096 (50%) | 2.053 | 2.564 | 3.145 | 4.696 |
| 5,325 (65%) | 3.051 | 2.943 | 5.468 | 4.704 |
| 6,144 (75%) | 3.658 | 2.834 | 7.274 | 3.483 |
| 7,373 (90%) | 3.488 | 3.551 | 4.929 | 5.049 |
| 8,192 (100%) | 3.939 | 3.435 | 5.508 | 5.776 |

At 75% the native scan took about 23% less time than the index at p50.
At 90% the index regained a small lead. At 100% the scan improved p50
but had a higher p99. The native scan had a lower p50 than the two-call
join at all ten tested levels. **Keep the index as the default.** The
measurements do not justify a fixed threshold for switching methods.

### Measurement conditions

- The [benchmark code](https://github.com/kalinpetrovbg/DiagonalDB/commit/0f763c4f5a653897570a49f2bd8188f7608ab133)
  ran on 2026-12-12 with Rust 1.100.1 in release mode, Linux x86-64 in
  Docker, four logical CPUs on an Intel Core i5-9300H.
- The [density design](paired-matrix.md#density-trial-design) uses eight
  hubs, 8,192 peers each, eight diagonal lanes, `Durability::Write` and a
  sealed, reopened store. Three seeded trials rotate query order.
- Each of ten fractions has 128 timed reads per method per trial, for
  **11,520** timed reads. All three methods use the same paired store.
  The two-call control needs a quiet store. Timing excludes writers and
  the diagnostic checks. A separate plain table supplies the expected
  records before timing.
- The [previous run](paired-matrix.md#when-does-a-scan-win) timed a plain
  scan as its third method. These are separate runs of DiagonalDB. Neither
  measures performance against other database products. The
  [follow-up](paired-experiments.md#read-policy) covers small rows,
  recent edits and held-out workloads. It retains explicit read selection.
