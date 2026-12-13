# Paired read selection and lane placement

[Documentation](README.md) · [Pair semantics](paired-matrix.md) · [Agent workload](agentbench.md)

**Keep the index as the default.** Even on rows with at least 85% of
partners in disagreement, the best read method changed with row width
and edit history. A second experiment holds reconciliation fixed and
changes where the engine stores the same edits.

[Read selection](#read-policy) · [Lane placement](#lane-placement) · [Indexed SQL](#indexed-sql-comparisons) · [Reproduction](#reproduction)

## Read policy

The original [density experiment](phase2-reconciliation.md#read-costs)
suggested that a scan can win on large, mostly disputed rows. We chose the
following conservative rule before measuring the held-out cases.

Use the index unless at least 1,024 pairs differ **and** the difference
count reaches 80% of all other catalog names. For a known site with zero
differences return immediately. The exact peer count would require finding
the union of the two axes. The catalog size minus one bounds that union
from above, so the calculated fraction is a lower bound. Unrelated or
deleted names can make the rule miss a useful scan. The benchmark includes
the count lookup, catalog bound, branch, read and result disposal. The
decision and both statements come from one snapshot. There is no new
per-write metadata.

- Use four hubs and 4, 9, 18, 128, 2,048 or 8,192 partners per hub. The
  first three widths match the public sample's median, p95 and maximum.
  Round each percentage to a count, keeping distinct counts only. The
  levels are 0, 1, 10, 50 and every five points from 65 through 100%.
- Trial 1 uses complete pairs. Hold out trials 2 through 4 with different
  seeds. In each block of eight mismatches, one lacks a forward statement
  and one lacks a reverse statement. Truncate the last block as needed.
  Within a trial, the same shuffled ranks define every level for each hub.
- Flip agreement for every fourth peer in the initial load. Seal it, commit
  the corrections and measure with recent edits in memory (`recent`).
  Seal again and measure before compaction (`layered`). Compact and reopen
  for the third measurement (`compact`). All three states have identical
  logical reports. Use eight diagonal lanes and `Durability::Write`.
- Check every ordered record against the input model and verify both index
  and count before timing. Use 128 reads per method per case, cycling
  through hubs. Rotate the first method across trials. No concurrent writers
  during this test. Each trial reports p50 and p99 separately.

### Decision rule

Compare policy latency to index latency for each matching case. Use the
median of per-case ratios for each held-out trial and storage state.
For dense workloads (2,048 or 8,192 peers, 85–100% differing), require a
p50 reduction of at least 5% and p99 within 5% of the index in at least
two of three trials **in each state**. For sparse workloads (at most 10%
differing), reject a regression above 5% at either percentile in at least
two trials in any state. Report small rows separately. These margins are
engineering tolerances. The benchmark uses the actual number of differing
pairs after rounding. Keep selection explicit if either check fails.

### Results

The [2,052 measurements](data/paired-policy.csv) summarize **262,656
timed reads**. Each entry below gives the median **p50 ratio / p99 ratio**
for that trial. A ratio of 1.30 means 30% more time than the index. The
number in parentheses counts cases per trial and state. Small rows have
4, 9 or 18 peers and overlap the sparse group. Rounding 85% of 8,192
to 6,963 puts that case just below the dense cutoff.

| Group | State | Trial 2 | Trial 3 | Trial 4 | Decision test |
|---|---|---:|---:|---:|---|
| dense (7) | recent | 1.305 / 1.211 | 1.440 / 1.277 | 1.456 / 0.940 | 0/3 pass |
| dense (7) | layered | 1.542 / 1.539 | 1.669 / 1.968 | 1.475 / 1.286 | 0/3 pass |
| dense (7) | compact | 1.160 / 1.080 | 0.979 / 1.191 | 1.276 / 1.538 | 0/3 pass |
| sparse (10) | recent | 1.000 / 1.000 | 1.000 / 1.000 | 1.000 / 1.000 | 0/3 regress |
| sparse (10) | layered | 1.000 / 1.000 | 1.000 / 1.000 | 1.000 / 1.300 | 1/3 regress |
| sparse (10) | compact | 1.000 / 1.000 | 1.000 / 0.998 | 1.000 / 1.002 | 0/3 regress |
| small (21) | recent | 1.000 / 1.000 | 1.000 / 1.000 | 1.040 / 1.080 | — |
| small (21) | layered | 1.000 / 1.000 | 1.000 / 1.000 | 1.040 / 1.100 | — |
| small (21) | compact | 1.000 / 1.000 | 1.000 / 0.934 | 1.000 / 1.035 | — |

The rule passed the sparse test and failed the dense test in every state.
At 8,192 peers after compaction it reduced p50 in six of nine held-out
dense cases. With the same reports spread across sealed tiles, it won
none of those nine. At 2,048 peers it won just one of 36 dense cases
across the three states. These breakdowns help explain the outcome.
Changing the rule now would require fresh validation data.

Keep using `diagonal` for the index and `scan_differences` for an explicit
scan. The candidate is available only under the `bench-internals` feature
for measurement. There is no change to the default API or file format.

## Lane placement

Every layout maintains exactly the same counts and index. The
[mixed workload](../crates/diagonal-bench/src/paired_placement.rs) loads
64 hubs with 128 shared peers, including six fixed differences per hub.
Each worker writes 1 then 0 to a matching pair. Every fourth cycle, it
reads the list between the two commits and checks both values of its own
edit. Other workers can have open differences at that instant. Full
checks compare the scan, index and counters at all 192 endpoints before
and after each run.

| Pattern | Edited names | What the test isolates |
|---|---|---|
| Independent | Eight hubs and 16 peers split into disjoint blocks per worker | Edits without a shared endpoint across writers |
| Strided | Multiply both selected positions by eight | Sensitivity to regular IDs with seven or eight lanes |
| Hot | All workers write to the first hub, each with its own peers | Contention on one shared diagonal counter |

Each configuration uses one, two or four writers with 8,192 commits and
1,024 indexed reads in total. Replay each seeded worker trace for all
three layouts and both lane counts. Rotate layout order across three
trials. Thread scheduling can change interleaving. The commit rate uses
the interval from the first worker starting to the last worker finishing,
including reads and checks. Commit latency includes building the transaction.
Read latency ends when the list is returned. The store uses `Durability::Write`.

**Busiest lane** is the largest share of the 40,960 logical cell versions
in the timed commits. Each commit changes a report, two index markers and
two endpoint counters. The calculation uses the actual assigned IDs and
the engine's placement function. A unit test compares the five destinations
with observed memtable cells. CPU time, lock waits and bytes written can
have different distributions.

### What changed with writer count

**A win with two writers turned into a loss with four.** With a stride of
eight and eight lanes, diagonal placement led all three two-writer trials.
Its median rate was 161,802 commits/s, against 141,756 by row and 136,750
with pair hashing. With four writers, hashing led all three trials. It
handled 52,399 commits/s against 25,314 on the diagonal, with read p99
falling from 2,136 to 620 µs.

Here is the four-writer slice of the [162 measurements](data/paired-placement.csv).
Each column shows the median of three trials.

| Pattern | Lanes | Layout | Commits/s | Commit p99 µs | Read p99 µs | Busiest lane |
|---|---:|---|---:|---:|---:|---:|
| independent | 7 | diagonal | 42,566 | 335.4 | 750.0 | 19.3% |
| independent | 7 | pair hash | 60,012 | 241.1 | 598.7 | 23.6% |
| independent | 7 | by row | 84,803 | 211.8 | 357.5 | 19.8% |
| independent | 8 | diagonal | 46,697 | 327.4 | 791.1 | 17.7% |
| independent | 8 | pair hash | 56,362 | 281.6 | 571.3 | 20.6% |
| independent | 8 | by row | 80,953 | 230.8 | 362.5 | 12.7% |
| strided | 7 | diagonal | 44,687 | 372.6 | 927.1 | 19.3% |
| strided | 7 | pair hash | 44,696 | 317.8 | 729.4 | 22.7% |
| strided | 7 | by row | 78,806 | 227.8 | 479.0 | 19.8% |
| strided | 8 | diagonal | 25,314 | 449.3 | 2136.4 | 60.0% |
| strided | 8 | pair hash | 52,399 | 267.4 | 619.8 | 21.4% |
| strided | 8 | by row | 29,087 | 307.5 | 2127.7 | 60.0% |
| hot | 7 | diagonal | 49,667 | 365.7 | 715.7 | 29.6% |
| hot | 7 | pair hash | 51,065 | 310.9 | 926.0 | 43.5% |
| hot | 7 | by row | 73,395 | 210.9 | 566.7 | 64.8% |
| hot | 8 | diagonal | 49,435 | 294.4 | 665.8 | 33.0% |
| hot | 8 | pair hash | 42,358 | 301.7 | 826.5 | 34.7% |
| hot | 8 | by row | 77,170 | 201.6 | 499.6 | 65.2% |

With eight lanes the strided hub IDs are congruent to 0 and the peer IDs
to 1 modulo eight. On the diagonal, the changed report and both index
markers land on lane 1, three of five versions. Seven lanes spread them
out. Still, the busiest lane alone cannot predict throughput. In the hot
case with eight lanes the by-row layout led with four writers despite
making 65.2% of its writes to one lane.

Across 18 combinations of pattern, writers and lanes, by-row placement
had the highest median throughput in 12, diagonal in five and pair hash
in one. The same layout led all three trials in only ten combinations
(eight by row, one diagonal and one pair hash). The diagonal count and
the list of differences work with every layout. Choose a placement by
testing the application's actual IDs and concurrency.

These are historical runs with the original blocking lane acquisition.
The [contention study](commit-contention.md) replays the traces with and
without reads and measures the revised waiting policy in `Write` mode.

## Indexed SQL comparisons

The [integer workload](paired-matrix.md#baseline-trial-design) asks each
program for the same ordered list of peers and both quantities. Every
hub has two populated statements for each of its 8,192 partners. There
are 24 hubs and 196,608 pairs. For each of three disagreement levels,
one client reads 384 lists, then makes 3,072 single-statement changes
in 1,536 cycles. The first commit changes a quantity and the second
restores it. Checks run before and after the edit phase.

The SQL design stores both quantities on one row, with the smaller name
first. Two covering partial indexes contain only unequal pairs, one for
each direction. The query combines both directions with `UNION ALL` and
orders the result by peer. These controls have no separate count to
maintain. Missing statements and stored nulls fall outside this workload.

With 82 unresolved pairs, the median time to retrieve the list was
**32.10 µs** in the embedded Rust program, **54.30 µs** in the Python
SQLite program and **169 µs** in the PostgreSQL client. These are fresh
runs of the [earlier workload](paired-matrix.md#full-results). Each value
is the median of the corresponding statistic across three trials. The
[63 rows](data/paired-controls.csv) also include the other Rust layouts
and plain scans.

| Differences | Program | Read p50 µs | Read p99 µs | Commit p50 µs | Commit p99 µs | Bytes |
|---:|---|---:|---:|---:|---:|---:|
| 0 | DiagonalDB | 0.20 | 1.50 | 4.00 | 8.60 | 1,531,720 |
| 0 | SQLite | 5.90 | 22.40 | 35.70 | 97.71 | 4,067,328 |
| 0 | PostgreSQL | 87.00 | 222.00 | 110.00 | 238.00 | 18,128,896 |
| 82 | DiagonalDB | 32.10 | 95.21 | 4.30 | 10.80 | 1,546,416 |
| 82 | SQLite | 54.30 | 102.61 | 38.00 | 91.51 | 4,149,248 |
| 82 | PostgreSQL | 169.00 | 488.00 | 116.00 | 248.00 | 18,391,040 |
| 8,192 | DiagonalDB | 3,581.72 | 5,276.19 | 4.20 | 8.20 | 2,778,304 |
| 8,192 | SQLite | 6,231.16 | 11,021.99 | 50.20 | 101.91 | 12,021,760 |
| 8,192 | PostgreSQL | 4,847.00 | 7,563.00 | 162.00 | 351.00 | 40,468,480 |

### Reading the numbers

- **DiagonalDB** calls the embedded Rust engine directly. It maintains the
  counts and index with eight diagonal lanes. A count of zero lets it
  return immediately. `Durability::Write` writes to the operating system
  without an fsync per commit. Size includes the sealed store.
- **SQLite 3.40.1** runs in process with Python 3.14.2. The
  [script](../crates/diagonal-bench/sqlite_paired.py) fetches every row
  into Python objects. It checks both indexes, uses WAL with synchronous
  NORMAL and disables automatic checkpoints. Size is the closed database
  file after loading.
- **PostgreSQL 17.11** runs in a private Linux container. The
  [script](../crates/diagonal-bench/postgres_paired.py) runs
  `VACUUM (FREEZE, ANALYZE)` after loading and checks the number of
  updated rows. The inspected generic plans used index-only scans in
  both directions. The server can choose custom plans at execution time.
  `pgbench` uses prepared statements over a Unix socket. It records
  transaction time in whole microseconds, including client work and
  result transfer. Timed writes use `synchronous_commit=off`. Size is
  `pg_total_relation_size` for the table including indexes, excluding
  cluster files and WAL.

Client overhead, durability guarantees and storage accounting differ.
The times describe these application paths on this host. Use the
same-engine tests above to isolate the effects of read selection and
physical placement.

## Reproduction

These runs used Linux x86-64 containers on the same Docker Desktop host
on 2026-12-13, with four logical CPUs on an Intel Core i5-9300H. Rust
1.100.1 built the [read policy](https://github.com/kalinpetrovbg/DiagonalDB/commit/f5591403c9a6dd30fd6eb3536ed3429a79f8557c)
and [placement workload](https://github.com/kalinpetrovbg/DiagonalDB/commit/6f619a7e1d9961ffe090ff9df54350ae3f51b978)
in release mode. Runs were sequential, with fresh temporary stores inside
the containers. Short timings can be sensitive to timer resolution and
host scheduling. The CSV files contain per-trial summaries.

```sh
cargo run --release --locked -p diagonal-bench -- density --policy
cargo run --release --locked -p diagonal-bench -- paired-placement
python docs/check_experiments.py --check
python docs/check_experiments.py
```

For the [indexed controls](https://github.com/kalinpetrovbg/DiagonalDB/commit/e0230399c4d8c84ef621cde2dff6222010edf743),
run each command three times. The recorded sequence ran DiagonalDB three
times, then alternated SQLite and PostgreSQL. The PostgreSQL command needs
Docker with the `postgres:17` image. It creates and removes its own
container with no network or host volumes. It never uses an existing server.

```sh
cargo run --release --locked -p diagonal-bench -- paired
python crates/diagonal-bench/sqlite_paired.py
python crates/diagonal-bench/postgres_paired.py
```

Add `--quick` to a benchmark for a smoke test. Use Python 3.10+ to
validate the committed data and recompute the ratios and medians. Save
fresh measurements separately so that the published results stay
reproducible.
