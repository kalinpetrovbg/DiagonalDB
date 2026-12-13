# Where concurrent paired commits spend time

[Documentation](README.md) · [CPU pressure](cpu-pressure.md) · [Synchronized writes](sync-commits.md)

A change to one report can affect four physical lanes. The first
[placement experiment](paired-experiments.md#lane-placement) found that
four writers often completed fewer commits per second than two, even
when they edited separate pairs. We separated the cost of acquiring
lanes from logging and making a change visible.

**With four writers and one read per eight commits, the median throughput
rose from 59,386 to 325,101 commits/s.** The median of the 54 individual
throughput ratios was 5.46×. The median commit p99 fell from 244 to 51 µs
and read p99 from 597 to 150 µs. These comparisons use the same engine
and the same `Write` durability setting on one synthetic workload.

[Measurements](#measurements) · [What changed](#what-changed) · [Reproduction](#reproduction)

## What changed

The original code acquired lane guards in ascending order. If a later
lane was busy, the writer could sleep while holding earlier lanes.
Even writers changing different pairs could have overlapping sets of
lanes. A writer also held its lanes while appending to the shared log.

The [store](../crates/diagonal-store/src/store.rs) and
[write-ahead log](../crates/diagonal-store/src/wal.rs) now use bounded
retries in `Durability::Write`.

1. A paired writer needing two to four lanes tries the full sorted set.
   If any lane is busy, the writer releases all partial guards and yields
   the processor. After 64 attempts it uses the usual blocking acquisition
   in the same order. No report, marker or count changes during a retry.
2. Both plain and paired writers can retry the log state mutex up to 12
   times with 16 processor spin hints per miss before blocking. File I/O
   for a group write happens outside this mutex.
3. If another thread is writing the log, a follower can release the mutex
   and yield up to 16 times before sleeping on the condition variable.
   On each return it checks for failure and verifies that the write
   covers the end of **its own record**. A follower can lead the next
   group if its record arrived too late for the current one.

All modes prepare the checksum before taking the log mutex and reserve
space for the record. Only the waiting policy for `Write` changed.
`Sync` remains the default. The lock order, snapshot rules, durability
requirements and file format stay the same. Short retries can consume
extra CPU. The [follow-up study](cpu-pressure.md) measures CPU time per
commit and tail latency on one, two and four logical CPUs. Neither study
measures energy use.

## Workload

Replay the [same seeded edits](../crates/diagonal-bench/src/paired_placement.rs)
with one, two or four writers. Keep all three patterns (independent,
strided and hot), all three placements (diagonal, pair hash and by row),
seven and eight lanes and all three seeds. Each trial starts with a fresh
store, 64 hubs, 128 shared peers and six fixed differences per hub.
Durability is `Write`. Each writer introduces and resolves differences
on its own pairs. The hot pattern shares a hub across workers.

Each configuration has four runs, rotating the order across trials.

- Commit 8,192 single-report edits with no reads.
- Repeat with 1,024 indexed reads, one between the edit and its repair
  in every fourth cycle per worker.
- Repeat each workload with five extra timers on the commit path.

All runs verify the index, count and full scan at all 192 endpoints
before and after timing. Mixed runs also check the caller's own two
values on every timed read. Wall time runs from the first worker starting
to the last worker finishing. It includes the reads and their checks.
Commit latency starts before transaction construction. Read latency
ends when the list is returned.

## What the timers cover

The [optional probe](../crates/diagonal-store/src/timing.rs) collects
elapsed durations locally on each worker. The ordinary commit path uses
no internal timer. Each stage reports total worker time divided by the
number of commits, in microseconds. The measurements include scheduling
delays. Several workers can wait at once.

| CSV field | Measured interval |
|---|---|
| `lanes_us` | Acquire all required write guards, including allocation, contention and any retries. |
| `append_us` | Encode the batch, append it to the shared in-memory log and obtain its timestamp. |
| `flush_us` | Satisfy the durability requirement, including waiting for a group write or writing it. |
| `publish_us` | Mark the timestamp complete and advance the visible prefix of the log. |
| `wait_us` | Wait for that timestamp to become visible after leaving the seal gate. |

The five intervals do not overlap within a commit. Their sum excludes
planning, reconciliation, updating memory, releasing locks and checking
seal limits. Zeroes in these columns identify runs with timers off.
A blank read p99 means that the run had no reads.

## Decision criteria

Evaluate the change using runs with internal timers off. Pair the same
seed, IDs, pattern, placement, lane count, writer count and read mix
before comparing. For each read mix, look for a median throughput gain
of at least 15% with four writers and a lower median commit p99 ratio.
Check that the median throughput ratio stays at or above 0.95 with one
and two writers. Report tail latencies, individual losses and the effect
of the timers separately. These thresholds guide the engineering decision
on this host. They give no guarantee for a particular deployment.

## Measurements

Each dataset has 648 rows. Each row summarizes one run of 8,192
commits. A group of 54 runs covers three patterns, three layouts, two
lane counts and three seeds. In each table, ratios are medians of
**matched per-run ratios**. A ratio of 1.20 means a 20% increase in that
metric. Dividing the two group medians can give a different answer.

### Throughput and latency

These runs have the internal timers off. Higher throughput ratios and
lower latency ratios are better. The last column counts individual
throughput wins.

| Writers | Reads | Before commits/s | After commits/s | Rate ratio | Commit p99 ratio | Read p99 ratio | Wins |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 0 | 297,556 | 313,880 | 1.057 | 0.949 | — | 45/54 |
| 1 | 1,024 | 257,496 | 270,876 | 1.051 | 0.956 | 0.991 | 46/54 |
| 2 | 0 | 178,585 | 401,795 | 2.242 | 0.171 | — | 54/54 |
| 2 | 1,024 | 164,908 | 353,140 | 2.101 | 0.189 | 0.355 | 54/54 |
| 4 | 0 | 68,821 | 446,616 | 5.962 | 0.135 | — | 54/54 |
| 4 | 1,024 | 59,386 | 325,101 | 5.456 | 0.217 | 0.257 | 54/54 |

The change met the decision criteria. It improved throughput in all 108
four-writer comparisons and all 108 two-writer comparisons. With one writer
it won 91 of 108 comparisons. The largest loss came in the first
independent trial with seven lanes and pair hashing. The rate fell by
39% with only writes and 38% with mixed traffic.

### Repeating the largest single-writer loss

We replayed that exact case [12 more times](data/contention-repeat.csv),
alternating which version ran first. For this follow-up, both benchmark
drivers were restricted to seed 1, independent edits, one writer, seven
lanes and pair hash. Each driver ran writes first, then mixed traffic,
with stage timers off and 8,192 commits each time. The engine sources
were unchanged. The repeat results are separate from the decision above.

| Reads | Median rate ratio | Minimum | Maximum | Wins |
|---:|---:|---:|---:|---:|
| 0 | 1.055 | 0.738 | 1.170 | 8/12 |
| 1,024 | 1.091 | 0.978 | 1.692 | 10/12 |

The original loss did not persist at the median. Single-writer timings
still vary enough that individual runs can be slower.

### Mixed workload with four writers

Each row covers six comparisons, three seeds on each of seven and eight
lanes. All use one indexed read per eight commits.

| Pattern | Layout | Rate ratio | Commit p99 ratio | Read p99 ratio | Wins |
|---|---|---:|---:|---:|---:|
| independent | diagonal | 5.420 | 0.274 | 0.279 | 6/6 |
| independent | pair hash | 5.537 | 0.190 | 0.232 | 6/6 |
| independent | by row | 4.528 | 0.174 | 0.284 | 6/6 |
| strided | diagonal | 6.046 | 0.187 | 0.169 | 6/6 |
| strided | pair hash | 5.690 | 0.226 | 0.256 | 6/6 |
| strided | by row | 4.185 | 0.256 | 0.246 | 6/6 |
| hot | diagonal | 5.684 | 0.210 | 0.251 | 6/6 |
| hot | pair hash | 5.442 | 0.215 | 0.256 | 6/6 |
| hot | by row | 3.169 | 0.320 | 0.387 | 6/6 |

### Commit stages

The time columns show medians of per-run mean times in µs with timers
enabled. The last column compares throughput with timers on to throughput
with timers off for the same version. Timing can change thread scheduling
and the number of records that share a log write.

| Version | Writers | Reads | Commit | Lanes | Append | Flush | Publish | Wait | Timed / ordinary rate |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Before | 1 | 0 | 3.60 | 0.04 | 0.30 | 2.11 | 0.04 | 0.02 | 0.923 |
| Before | 1 | 1,024 | 3.64 | 0.04 | 0.29 | 2.12 | 0.05 | 0.02 | 0.932 |
| Before | 2 | 0 | 10.90 | 2.11 | 0.54 | 5.59 | 0.08 | 0.03 | 0.993 |
| Before | 2 | 1,024 | 10.42 | 1.86 | 0.55 | 5.17 | 0.08 | 0.03 | 0.960 |
| Before | 4 | 0 | 56.45 | 36.20 | 1.91 | 6.47 | 0.09 | 0.03 | 0.955 |
| Before | 4 | 1,024 | 52.79 | 27.54 | 2.03 | 6.86 | 0.09 | 0.03 | 0.960 |
| After | 1 | 0 | 3.45 | 0.05 | 0.19 | 2.07 | 0.04 | 0.02 | 0.921 |
| After | 1 | 1,024 | 3.46 | 0.05 | 0.19 | 2.09 | 0.05 | 0.02 | 0.929 |
| After | 2 | 0 | 4.71 | 0.14 | 0.23 | 3.10 | 0.07 | 0.04 | 1.054 |
| After | 2 | 1,024 | 4.88 | 0.25 | 0.27 | 2.95 | 0.08 | 0.03 | 0.957 |
| After | 4 | 0 | 8.97 | 1.92 | 0.64 | 4.56 | 0.09 | 0.04 | 0.980 |
| After | 4 | 1,024 | 9.51 | 1.89 | 0.54 | 4.04 | 0.10 | 0.04 | 0.902 |

With four writers, the largest measured interval was originally lane
acquisition. Its mixed-workload median fell from 27.54 to 1.89 µs. The
final visibility wait stayed below 0.05 µs at the median. After the change,
log flushing is the largest measured stage. Timers themselves changed
throughput by as much as 10% at the group median.

An earlier attempt to retry only the lane guards with short spins missed
the four-writer target. We kept the bounded fallback and tested yielding
alongside the group write changes. The final comparison includes the
checksum and allocation changes. It measures their combined effect.

## Reproduction

The [baseline code](https://github.com/kalinpetrovbg/DiagonalDB/commit/ded551a3f2b2f5060c42dcd04697020e5047ebe0)
produced the [before CSV](data/contention-before.csv). The
[revised code](https://github.com/kalinpetrovbg/DiagonalDB/commit/b021010b03374cf2503a9538a58d6435795a4c16)
produced the [after CSV](data/contention-after.csv). Run the first command
at each revision, keeping the outputs separate. The second command checks
the published CSVs and report using Python 3.10+ and the standard library.

```sh
cargo run --release --locked -p diagonal-bench -- paired-placement --contention
python docs/check_contention.py --check
```

Add `--quick` for a correctness run with one seed and 256 commits per
configuration. Omit `--check` to print the tables. The release runs on
2026-12-13 used Rust 1.100.1 in Linux x86-64 containers with four logical
CPUs available on an Intel Core i5-9300H. Versions ran sequentially on
the same Docker Desktop host. The experiments reuse the same workloads
during tuning and evaluation. Scheduling, background activity and storage
can affect the results. Recheck on the intended hardware before choosing
writer counts or durability settings.
