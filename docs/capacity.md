# How many live reports fit on one machine?

[Documentation](README.md) · [Storage engine](phase1-engine.md) · [Agent history size](agent-history.md#what-is-retained)

This study counts occupied report cells in a paired matrix. A single
agent task can also create two participant projections, event records
and retry receipts. Use the [agent retention measurements](agent-history.md#what-is-retained)
when planning a contract workload.

**40 million live reports passed a complete check after reopening.**
The largest store in this series reopened in 3.13 seconds and used
2,683 MiB of resident memory at the highest recorded reading. This
is a verified workload size. The exact capacity of the host is unknown.

## Loading and editing

| Live reports | New reports/s | Batch p99 ms | Edits/s | Commit p99 ms | Read p99 µs |
|---:|---:|---:|---:|---:|---:|
| 1,000,000 | 102,182 | 12.83 | 126.5 | 13.45 | 86.4 |
| 5,000,000 | 96,695 | 43.68 | 122.8 | 23.24 | 161.1 |
| 10,000,000 | 93,042 | 54.11 | 124.4 | 18.20 | 110.0 |
| 20,000,000 | 104,672 | 41.41 | 165.0 | 14.04 | 147.7 |
| 40,000,000 | 88,956 | 55.68 | 124.1 | 33.30 | 368.3 |

The [benchmark](../crates/diagonal-bench/src/capacity.rs) grows the
dataset in blocks of a million live reports. Each block contains 1,000
hubs with 500 partners each. Both sides report on every pair. Five of
each hub's 500 partners initially disagree. Blocks have separate names.
This keeps the number of partners per site fixed as the store grows.

- **Load.** One writer commits a batch of 1,000 integer reports for each
  hub. The rate includes data generation, building transactions, commits
  and automatic maintenance. Batch p99 measures the commit calls alone.
- **Edit.** The same writer then issues 1,024 single-report corrections
  on eight existing pairs of the first hub. After every commit the writer
  reads that hub's diagonal and checks its length. Edits/s includes this
  work. The last two columns measure the individual calls. Repeated edits
  add no live reports.

Every transaction uses the default `Sync` setting and eight diagonal
lanes. A one-report commit and a 1,000-report commit both wait for log
synchronization. The two rates describe different workloads.

## Storage and reopening

| Live reports | Files MiB | RSS on reopen MiB | Peak RSS MiB | Reopen ms |
|---:|---:|---:|---:|---:|
| 1,000,000 | 4.9 | 144.1 | 188.8 | 32.9 |
| 5,000,000 | 27.2 | 244.3 | 366.2 | 185.3 |
| 10,000,000 | 56.3 | 963.4 | 1,057.1 | 612.9 |
| 20,000,000 | 115.0 | 1,422.1 | 1,422.1 | 1,639.7 |
| 40,000,000 | 232.1 | 2,538.8 | 2,683.3 | 3,130.4 |

Each dataset runs in a fresh process. After the edits, a final seal and
close precede the file size measurement. The file column sums logical
lengths in the store directory. The small increasing integers in this
fixture compress well with variable-length encoding. Disk use will
differ for strings and other distributions.

Reopen time measures opening the sealed store in the same process, with
the operating system cache left intact. RSS is resident process memory
immediately after reopening. Peak RSS takes the larger of that reading
and Linux `VmHWM` after verification. The readings are approximate. At
20 million reports the earlier RSS exceeded the later high-water counter
by 244 KiB. The CSV retains both original values. Neither value measures
total system memory.

The verifier derives the expected partner names, both values and the
number of differences from the block geometry and final edits. It
checks every endpoint, including all matching pairs. It also compares
the stored index and count with a complete scan at each endpoint.
Only a completed verification produces a CSV row.

## Memory limit

The current [tile layout](../crates/diagonal-store/src/tile.rs) loads
the reports and rebuilds a row index in memory. In this build each live
report needs at least a 24-byte value slot, a 4-byte row ID and a 12-byte
row index entry. This excludes the catalog, differences, diagonal counters,
spare capacity, superseded entries and temporary work during maintenance.

One billion reports would therefore require at least 40,000,000,000 bytes
of memory for these three structures alone. The VM had 5.79 GiB available
in total. The benchmark detected that the minimum exceeded the container
limit before generating the data. A billion reports remains unverified.
Testing that scale calls for more memory or a storage design that can read
selected segments from disk without loading every value and row entry.

## Reproduction

The [measurements](data/capacity.csv) used [revision f9951b7](https://github.com/kalinpetrovbg/DiagonalDB/commit/f9951b7155a3be6bd2b699e6b1ea3625ef3a0e28)
on 2026-12-13 with Rust 1.100.1, Linux x86-64 on Docker Desktop, four
logical CPUs on an Intel Core i5-9300H and a temporary Docker volume.
The benchmark container had 3 GiB of RAM and no swap. Each size ran
once. The separate 40 million run overlapped a Rust test suite in another
container for part of its load. Treat this as a capacity check. These
single runs cannot establish a latency trend on the shared virtual disk.

Run on Linux from the repository root with a dedicated temporary directory.
Each numeric argument is the number of millions of reports. The quick
check uses 10,000 reports and 32 edits.

```sh
cargo build --locked --release -p diagonal-bench
target/release/diagonal-bench capacity --quick
target/release/diagonal-bench capacity 1
python docs/check_capacity.py --check
```

For larger runs check available RAM first. The minimum size check uses
Linux cgroup v2 when a numeric limit is available. Additional allocations
can exhaust memory well below that theoretical bound.
