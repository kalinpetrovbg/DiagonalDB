# Four writers under CPU pressure

[Documentation](README.md) · [Concurrent commits](commit-contention.md) · [Group policy](sync-groups.md)

[Cached writes](#write) · [Synchronized writes](#sync) · [Matched comparisons](#matched-comparisons) · [Reproduction](#reproduction)

The [contention study](commit-contention.md) showed that four writers
spent much of their time waiting for lane locks. Short retries improved
throughput on a host with four logical CPUs. What happens when those same
writers must share one or two CPUs? This experiment measures the CPU
time paid for each commit as well as elapsed time and tail latency.

**With four writers sharing two logical CPUs, cached writes got faster
in 11 of 12 comparisons and used less CPU time per commit in nine.**
The default synchronized mode showed no consistent speedup. These results
compare DiagonalDB revisions on a synthetic workload in a Linux VM.

![Four writers. Paired bars show throughput and CPU time per commit before and after the change, with separate scales for Write and Sync.](img/cpu-pressure.svg)

## What changed between versions

All three binaries use the same [driver](../crates/diagonal-bench/pressure.py)
and [Rust workload](../crates/diagonal-bench/src/paired_placement/pressure.rs).
Only the storage crate varies.

| Label | Storage code |
|---|---|
| [before](https://github.com/kalinpetrovbg/DiagonalDB/commit/ded551a3f2b2f5060c42dcd04697020e5047ebe0) | Original blocking lane acquisition and group writes. |
| [retry](https://github.com/kalinpetrovbg/DiagonalDB/commit/7e1feabdc06562286994379a94dd3cace4bc3601) | Bounded retries for the lane set, log mutex and group writer in `Write`. |
| [current](https://github.com/kalinpetrovbg/DiagonalDB/commit/b054960eaf4e3a03fee132883bcda9e6c265a9b4) | Also reserves record space and computes the checksum before taking the log mutex. |

Each row below gives medians over 12 runs, combining three edit patterns
and four seeds. The p99 columns are medians of run-level percentiles.
Throughput counts commits, with an indexed read for every eight commits.
CPU time per commit includes those reads. Higher throughput and lower
CPU time and latency are preferable.

## Write

`Durability::Write` waits for the operating system to accept the log
records. It allows cached writes. Each run has 4,096 commits and 512
indexed reads.

| CPUs | Version | Commits/s | CPU µs/commit | Commit p99 µs | Read p99 µs |
|---:|---|---:|---:|---:|---:|
| 1 | before | 270,355 | 3.71 | 6.2 | 5.2 |
| 1 | retry | 266,927 | 3.76 | 6.4 | 5.5 |
| 1 | current | 281,069 | 3.57 | 6.2 | 5.4 |
| 2 | before | 178,844 | 6.69 | 129.8 | 176.4 |
| 2 | retry | 318,044 | 5.64 | 65.8 | 28.0 |
| 2 | current | 320,464 | 5.74 | 49.1 | 26.1 |
| 4 | before | 52,414 | 29.42 | 287.9 | 710.8 |
| 4 | retry | 263,677 | 11.52 | 61.4 | 153.2 |
| 4 | current | 308,929 | 10.62 | 62.8 | 146.4 |

On two CPUs, retries alone improved throughput in all 12 comparisons.
The current version cut median commit p99 from 129.8 to 49.1 µs and
read p99 from 176.4 to 26.1 µs. Its one throughput loss came on the hot
pattern with seed 102, from 260,726 to 191,196 commits/s. On one CPU,
retries alone helped in just five comparisons.

The current version also processed more commits per second on two CPUs
than on four in nine of 12 matched runs. The VM reported two cores with
two logical CPUs each. Scheduling and sibling threads may affect these
short runs. Test the actual host and workload before limiting CPU affinity.

## Sync

`Durability::Sync` is the default. Each commit waits for the log to
synchronize through its own record. A group can share a synchronization.
The retry policy is inactive here, so only the before and current engines
run. The slower synchronized trials use the first quarter of each worker's
edit sequence, with 1,024 commits and 128 reads per run. Both versions
perform real synchronization on the same virtual disk. No delay is injected.

| CPUs | Version | Commits/s | CPU µs/commit | Commit p99 µs | Read p99 µs |
|---:|---|---:|---:|---:|---:|
| 1 | before | 526 | 51.08 | 18,248.7 | 45.1 |
| 1 | current | 611 | 47.05 | 37,170.4 | 38.3 |
| 2 | before | 725 | 55.93 | 20,978.6 | 64.6 |
| 2 | current | 699 | 52.35 | 23,081.2 | 74.0 |
| 4 | before | 589 | 92.35 | 24,643.6 | 163.1 |
| 4 | current | 656 | 81.34 | 17,426.0 | 115.2 |

The current version was faster in 15 of 36 matched trials across all
CPU sets. On two CPUs the median fell from 725 to 699 commits/s and
median commit p99 rose from 21.0 to 23.1 ms. Across all synchronized
runs, commit p99 ranged from 6.38 to 70.55 ms. The
[follow-up study](sync-commits.md) separates waiting for a group
from writing and synchronizing the log.

## Matched comparisons

Pair each run with the baseline for its exact seed, pattern, CPU set and
durability. The columns give the median of those 12 ratios. For example,
a rate ratio of 1.20 means 20% more commits per second. A CPU ratio of
0.80 means 20% less CPU time per commit. Ratios of the separate medians
above can differ. The last two columns count individual comparisons.

| Mode | CPUs | Version vs before | Rate | CPU | Commit p99 | Read p99 | Higher rate | Less CPU |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| write | 1 | retry | 0.983 | 1.017 | 1.050 | 1.042 | 5/12 | 5/12 |
| write | 1 | current | 1.039 | 0.960 | 0.953 | 1.058 | 11/12 | 11/12 |
| write | 2 | retry | 1.570 | 0.866 | 0.498 | 0.217 | 12/12 | 8/12 |
| write | 2 | current | 1.672 | 0.901 | 0.401 | 0.158 | 11/12 | 9/12 |
| write | 4 | retry | 4.739 | 0.391 | 0.219 | 0.237 | 12/12 | 12/12 |
| write | 4 | current | 5.449 | 0.382 | 0.230 | 0.218 | 12/12 | 12/12 |
| sync | 1 | current | 0.927 | 1.030 | 1.811 | 0.937 | 5/12 | 4/12 |
| sync | 2 | current | 0.977 | 0.972 | 1.155 | 1.033 | 4/12 | 7/12 |
| sync | 4 | current | 1.165 | 0.934 | 0.836 | 0.645 | 6/12 | 8/12 |

## How the runs work

- The [180 trials](data/cpu-pressure.csv) ran sequentially on 2026-12-13
  with Linux x86-64 on Docker Desktop, Rust 1.100.1 in release mode and
  an Intel Core i5-9300H. The container could use four logical CPUs.
  `taskset` restricts each process and its workers to CPU 0, CPUs 0 and
  2, or CPUs 0 through 3. CPUs 0 and 2 were on separate cores according
  to the guest topology. The four-CPU group serves as a control.
- Each fresh store has eight diagonal lanes, 64 hubs, 128 shared peers
  and six fixed differences per hub. Each of four writers toggles and
  repairs owned pairs. The [placement protocol](paired-experiments.md#lane-placement)
  defines independent, strided and hot access. Trial seeds 101–104 are
  separate from the earlier study. For each configuration, before and
  current alternate which runs first. The retry build rotates position.
- An edit checksum matches the ordered worker traces across versions
  and CPU sets. Each timed read checks the values of the worker's own
  edit. All 192 endpoints pass the index, count and full scan checks
  before and after each run. Scheduling can change the interleaving.
- Elapsed time and Linux cgroup v2 `cpu.stat` usage cover worker creation,
  the start barrier, commits, reads, result checks and joins. The container
  runs one benchmark process at a time with the driver shell waiting.
  Loading, sealing, endpoint verification and percentile sorting fall
  outside both intervals. CPU time sums scheduled time across threads
  and can exceed wall time. Time asleep waiting for storage contributes
  to wall time.
- The workloads are synthetic. Each synchronized trial has only 128
  reads, so a few slow calls can move read p99. CPU affinity, scheduling,
  host activity and the virtual disk can all change the results. Compare
  versions within the same mode. This experiment makes no change to the
  storage engine, durability guarantees or default settings.

## Reproduction

Use a full Git checkout with the three storage revisions above and the
benchmark revision below, Python 3.10+ and
Docker with a Linux cgroup v2 environment, the `rust:1-slim` image and
CPUs 0 through 3 available. The driver pins the published
[benchmark revision 0f32049](https://github.com/kalinpetrovbg/DiagonalDB/commit/0f320496f342b2cdad3c265449c36998902803ca)
to keep the CLI compatible with all three storage versions. It creates
temporary stores in the container and disables container networking.
Run from the repository root.

```sh
python crates/diagonal-bench/pressure.py --quick
python crates/diagonal-bench/pressure.py > pressure-local.csv
python docs/check_pressure.py --check
python docs/figures.py --check
```

The quick command runs five short trials on CPUs 0 and 2. Keep fresh
measurements separate from the committed data. Omit `--check` from the
pressure validator to print the tables. The figures command verifies
that the chart matches the CSV.
