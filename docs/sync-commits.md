# Where synchronized commits spend their time

[Measurements](#commit-latency-and-throughput) · [Groups](#records-per-synchronization) · [Timing checks](#checking-each-commit) · [Reproduction](#reproduction)

The [CPU pressure experiment](cpu-pressure.md#sync) found no consistent
speedup in the default `Durability::Sync` mode. One writer can synchronize
several records for other writers. A long wait can therefore mean that
another thread is doing the disk work on its behalf.

**With four writers, a synchronization was in progress during 98.75% of
total commit time.** Each call covered 2.32 records on average. For the
slowest 1% of commits, the overlap reached 99.59%. These measurements
point to the cost of synchronization on this virtual disk. They give
little reason to expect a faster lock handoff alone to fix slow commits.

![Share of elapsed commit time during synchronization by the same writer or another writer, for all commits and for the slowest one percent.](img/sync-overlap.svg)

## Commit latency and throughput

Each row gives the median of 12 runs. Each run has 1,024 commits and
128 indexed reads. Latencies are medians of run-level percentiles.
The **Off** rows use the ordinary commit path. Both paths measure
latency from transaction construction through the return from commit.

| Writers | Internal timers | Commits/s | Commit p50 ms | Commit p99 ms |
|---:|---|---:|---:|---:|
| 1 | Off | 125.3 | 7.41 | 20.35 |
| 1 | On | 125.7 | 7.53 | 20.75 |
| 4 | Off | 289.1 | 14.08 | 46.29 |
| 4 | On | 278.3 | 14.14 | 63.07 |

With the internal timers off, four writers completed more than twice as
many commits per second as one writer. An individual commit typically
took longer. A writer arriving just after the group takes its buffer
can wait for that group to finish and then for its own to synchronize.

### Cost of profiling

Divide each profiled result by the ordinary result on the same edits.
The first three columns after the writer count give the medians of those
12 ratios. A rate ratio below 1 means fewer commits per second. A latency
ratio above 1 means slower commits.

| Writers | Rate ratio | p50 ratio | p99 ratio | Rate ratio range |
|---:|---:|---:|---:|---:|
| 1 | 0.940 | 1.029 | 1.113 | 0.601–1.573 |
| 4 | 0.966 | 1.006 | 1.579 | 0.429–1.669 |

The median paired rate fell by 6.0% with one writer and 3.4% with four.
With four writers the profiled p99 was 57.9% higher by the same measure.
The control alone had p99 values from 16.30 to 67.52 ms. These ratios
include sampling work, scheduling and storage variation. They cannot
isolate a fixed cost per timer. Use the ordinary path for decisions
about speed. A median of paired ratios can differ from a ratio of the
two medians above.

## Records per synchronization

One group consists of all the records covered by a single successful
`sync_data()` call since the previous call. The first four count columns
give the number of groups of each size across the 12 profiled trials.
Each writer count accounts for 12,288 records. Call percentiles are
medians of per-run percentiles.

| Writers | 1 record | 2 records | 3 records | 4 records | Calls | Records/call | Call p50 ms | Call p99 ms |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 12,288 | 0 | 0 | 0 | 12,288 | 1.00 | 7.49 | 20.70 |
| 4 | 914 | 2,182 | 1,790 | 410 | 5,296 | 2.32 | 7.55 | 54.67 |

With four writers, 3,096 of the 5,296 calls served one or two records.
Larger groups could reduce the number of calls. Waiting to form a group
can also raise latency when traffic is light.

## Where the time goes

The first four percentages divide the sum of elapsed commit times
across the profiled runs. Each worker contributes its own elapsed time.
Concurrent workers can wait during the same millisecond. The slowest 1%
includes the 11 longest commits in each run, 132 per writer count.

| Writers | Commits | Group wait | Write | Own sync | Other | Any sync overlap |
|---:|---|---:|---:|---:|---:|---:|
| 1 | All | 0.00% | 0.24% | 99.55% | 0.21% | 99.55% |
| 1 | Slowest 1% | 0.00% | 0.04% | 99.92% | 0.04% | 99.92% |
| 4 | All | 74.39% | 0.07% | 25.17% | 0.36% | 98.75% |
| 4 | Slowest 1% | 90.10% | 0.01% | 9.82% | 0.07% | 99.59% |

- **Group wait** covers all condition variable waits, including waking up
  and reacquiring the log mutex. A waiting writer can lead the next group.
- **Write** measures the group leader's `write_all`. **Own sync** measures
  that leader's `sync_data`. Both intervals include scheduling delays.
- **Other** is the remaining time, including transaction construction,
  acquiring lanes, appending, publishing and checking seal limits.
- **Any sync overlap** is a separate calculation. Intersect each commit
  interval with every in-flight `sync_data` interval on this log. The file
  lock serializes those calls. The overlap includes the writer's own call
  and can include part of an earlier group or a later group. A concurrent
  operation can make progress during that time. Overlap alone cannot
  establish why a thread was waiting.

In the four-writer runs, workers spent 74.39% of their time waiting on
the condition variable. Another writer was inside `sync_data` for 73.58%
of total commit time. These intervals can overlap. The chart partitions
time by whose sync call was active, independently of the stage breakdown.

## What to try next

For [step 9](../ROADMAP.md#9-act-on-the-measurements), repeat the control
on representative storage to establish how much p99 varies. Test whether
more concurrent records can share each synchronization without delaying
a lone writer. Compare call counts in profiled runs and evaluate latency
and throughput on fresh runs with internal timers off. Keep the existing
policy if the change cannot beat the variation in the control. This
study leaves group formation and the default durability unchanged.

## Checking each commit

The [log probe](../crates/diagonal-store/src/timing.rs) captures each
call's start, finish and target byte offset on its leader. Under the log
mutex it records each writer's own record end and the synchronized prefix
that permits the writer to return. The [benchmark](../crates/diagonal-bench/src/paired_placement/sync.rs)
reconstructs the groups after all workers join. It checks every profiled
record against the first call covering its end and the actual prefix the
writer observed. Both calls must have finished by the time it returned.
A follower can observe a later prefix if another group finished before
the follower woke up.

The [log tests](../crates/diagonal-store/src/wal.rs) hold one group in
flight while a later report arrives and require a second synchronization.
Another test injects a synchronization failure and checks that neither
record in the group receives a successful acknowledgement. These tests
exercise the software's response to the file API. Power loss and device
behavior require separate tests.

## Reproduction

The [48 trials](data/sync-commits.csv) ran sequentially on 2026-12-13
using [revision 8ba3b56](https://github.com/kalinpetrovbg/DiagonalDB/commit/8ba3b565e78a7a9f0cf63b7e38c737e66c304afc),
Rust 1.100.1 in release mode, Linux x86-64 on Docker Desktop, four
logical CPUs and an Intel Core i5-9300H. The stores used the container's
writable layer on the virtual disk. Storage and scheduling can vary across
hosts and even between adjacent runs.

Each trial starts with a fresh store, eight diagonal lanes, 64 hubs and
128 peers. A seal starts a fresh log. Setup, endpoint checks, sorting
and analysis are outside the timed interval. Throughput spans the first
worker starting to the last one finishing and includes the reads and
their value checks. The index, count and scan agree for all 192 endpoints
before and after each trial.

The [edit patterns](paired-experiments.md#lane-placement) are independent,
strided and hot, with seeds 201–204. Each pair of trials uses the same
per-worker edits and alternates which mode runs first across seeds.
Thread scheduling can change group membership. The CSV uses microseconds.
Zeros in the internal columns of the control rows mean profiling was off.

```sh
cargo run --release --locked -p diagonal-bench -- paired-sync --quick
cargo run --release --locked -p diagonal-bench -- paired-sync > sync-local.csv
python docs/check_sync.py --check
python docs/figures.py --check
```

The quick run checks 12 short trials. Keep fresh data separate from the
published CSV. Omit `--check` from the validator to print the table rows.
