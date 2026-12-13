# Should synchronized commits form larger groups?

[Documentation](README.md) · [Synchronized commits](sync-commits.md) · [Process recovery](process-recovery.md)

**Keep the current policy.** With four writers the candidate's median
paired throughput gain was 9.3%, below the 15% target. Its apparent
48.1% reduction in p99 came with 87.0% variation between the two runs
of the same control binary. Only seven of twelve workloads improved p99.
The single-writer p99 ratio also exceeded the 1.05 limit. These runs
cannot establish a reliable latency benefit on this host. We removed
the experimental sleep.

**Performance criteria failed.**

## Ordinary commits

These are medians across the twelve workloads for each writer count.
The control value for each workload is the mean of two runs of the
unchanged binary. The internal log timers are off throughout this table.

| Writers | Version | Commits/s | Commit p50 ms | Commit p99 ms |
|---:|---|---:|---:|---:|
| 1 | Control | 124.5 | 7.58 | 21.03 |
| 1 | Candidate | 123.3 | 7.66 | 22.77 |
| 4 | Control | 285.8 | 14.27 | 41.37 |
| 4 | Candidate | 306.2 | 13.85 | 28.55 |

## Matched comparisons

These ratios pair the same edits before taking the median. A rate ratio
above one is faster. A latency ratio below one is faster. The two
variation columns show how far apart the two unchanged runs were, as a
fraction of their mean. The last column counts individual workloads
where the candidate lowered p99.

| Writers | Rate | p50 | p99 | Rate variation | p99 variation | Lower p99 |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 0.990 | 0.999 | 1.055 | 1.7% | 43.6% | 6/12 |
| 4 | 1.093 | 0.970 | 0.519 | 7.4% | 87.0% | 7/12 |

## Group sizes

The separate instrumented runs use 3,072 records per version and writer
count. Each run checks that a successful sync covered every transaction
before its caller returned. The [group profiler](sync-commits.md#checking-each-commit)
also verifies the observed synchronized position against the log.

| Writers | Control calls | Candidate calls | Control records/call | Candidate records/call |
|---:|---:|---:|---:|---:|
| 1 | 3,072 | 3,072 | 1.00 | 1.00 |
| 4 | 1,315 | 1,234 | 2.34 | 2.49 |

With four writers the candidate needed 81 fewer calls for the same
3,072 records. The grouping window did increase the size of a typical
group, but the improvement fell short of the throughput target.

## Decision rule

The [previous study](sync-commits.md) measured 2.32 records per
synchronization with four writers. Test one change. When a writer has
waited for an active group and becomes the next leader, reserve leadership,
release the log mutex and allow 100 µs for other writers to join before
taking the buffer. A lone writer starts immediately. Keep `Sync` and
the check on each transaction's own record.

Use fresh seeds 301–304 with the same independent, strided and hot edits,
one or four writers, eight diagonal lanes, 1,024 commits and 128 reads.
Use a Docker volume for the store. Run the ordinary baseline twice and
the candidate once per case. Rotate execution order. Profile groups
separately with seed 305. Keep all internal timers off for the decision.

For each workload divide the candidate result by the mean of the two
controls. Estimate variation as the absolute difference between controls
divided by their mean. Evaluate these criteria before changing the default.

- With four writers require a median rate ratio of at least 1.15 and a
  median commit p99 ratio of at most 0.90. Both improvements must exceed
  the respective median control variation. At least eight of twelve
  cases must improve p99.
- With one writer require median rate of at least 0.95 of the control and
  a median p99 ratio of at most 1.05.
- Require fewer synchronization calls for four writers, the same answers
  at every endpoint and successful log coverage and recovery checks.
  Keep the existing implementation if any requirement fails.

## Reproduction

The [driver](../crates/diagonal-bench/sync_groups.py) builds two fixed
revisions from a full checkout. The [control and criteria](https://github.com/kalinpetrovbg/DiagonalDB/commit/82fb44f24418b9df6d1310edd8de3179d4c3338f)
precede the [experimental grouping window](https://github.com/kalinpetrovbg/DiagonalDB/commit/158dbf0a71eb643a52ca0ea7d1718a083e1e025e).
The leader reserves the next group before releasing the log mutex.
Other writers can append during its sleep. The operating system can
resume the leader later than the requested 100 µs.

The [84 trials](data/sync-groups.csv) ran sequentially on 2026-12-13
with Rust 1.100.1 in release mode, Docker Desktop on Linux x86-64 with
four logical CPUs on an Intel Core i5-9300H and a fresh anonymous Linux
volume. Both versions use the same virtual disk. This measures a local
Docker deployment. The result can change with storage and scheduling.
Every fresh store checks the count, index and scan at 192 endpoints
before and after timing. The [paired workload](sync-commits.md#reproduction)
defines the elapsed and commit intervals.

```sh
python crates/diagonal-bench/sync_groups.py --quick
python crates/diagonal-bench/sync_groups.py > groups-local.csv
python docs/check_groups.py --check
```

The first command runs ten short trials. The validator uses the committed
CSV. Omit `--check` to print the table rows and performance decision.
