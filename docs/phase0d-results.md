# Phase 0d: failover, 3 copies against parity in every row

*Date: 2026-12-09 · Code: `crates/diagonal-bench/src/fault.rs`, `phase0d.rs`, `failover` mode*

## Question

Section 5 of [diagonal-storage.md](diagonal-storage.md) proposed protecting
the diagonal layout with Reed-Solomon parity inside every row band, instead
of copying data three times. It claimed four things:

1. half the storage (or less) for the same protection;
2. degraded reads cost almost nothing extra, because a row read already
   fans out;
3. load stays balanced after a failure, with no hotspot on a surviving copy;
4. a lost lane is rebuilt faster, from every survivor at once.

## What was compared

All three schemes survive **any two lane failures**. 8 lanes, 1,048,576
rows × 16 columns, 32 clients, cluster-node cost model.

| scheme | layout | storage |
|---|---|---|
| 3 copies, k=1 | sharded column store; each shard copied to the next 2 lanes | 3.00× |
| row parity k=4 p=2 | row `r` on lanes `r..r+4`, 2 parity shards on `r+4, r+5` | 1.50× |
| row parity k=6 p=2 | row `r` on lanes `r..r+6`, 2 parity shards on `r+6, r+7` | 1.33× |

Failure states: healthy, lane 0 down, lanes 0 and 1 down (adjacent, the worst
case for contiguous bands). A degraded read pays 2 µs on the client to
decode. 12 new tests check that every row and every column stays readable
with any two dead lanes, that three dead lanes lose data, and that plans
never touch a dead lane.

## Results: cluster nodes, 8-byte cells

Each cell: throughput · p99 · lane imbalance (busiest ÷ average) · share of
reads that were degraded.

| scheme | state | point reads, zipf | mixed, 1% scans | column scans |
|---|---|---|---|---|
| 3 copies | healthy | 57.6k/s · 2.64ms · 1.37× · 0% | 35.1k/s · 4.12ms · 1.19× · 0% | 871/s · 36.76ms · 1.00× |
| 3 copies | 1 down | 37.3k/s · 3.14ms · **2.11×** · 17% | 22.2k/s · 7.33ms · 1.89× · 17% | 538/s · 65.07ms · 1.64× |
| 3 copies | 2 down | 34.4k/s · 3.14ms · **2.29×** · 30% | 19.6k/s · 8.89ms · 2.16× · 30% | 445/s · 80.80ms · 2.00× |
| parity k=4 p=2 | healthy | 18.4k/s · 3.11ms · 1.08× · 0% | 15.4k/s · 4.61ms · 1.06× · 0% | 871/s · 36.76ms · 1.00× |
| parity k=4 p=2 | 1 down | 15.3k/s · 3.21ms · **1.30×** · 54% | 8.5k/s · 13.20ms · 1.46× · 53% | **187/s · 170.98ms** · 1.72× |
| parity k=4 p=2 | 2 down | 12.8k/s · 3.21ms · 1.55× · 65% | 5.8k/s · 21.79ms · 1.72× · 64% | **105/s · 305.21ms** · 1.89× |
| parity k=6 p=2 | healthy | 12.8k/s · 3.21ms · 1.03× · 0% | 11.3k/s · 5.00ms · 1.03× · 0% | 871/s · 36.76ms · 1.00× |
| parity k=6 p=2 | 1 down | 11.2k/s · 3.21ms · 1.19× · 77% | 7.7k/s · 11.40ms · 1.20× · 76% | 233/s · 137.43ms · 1.28× |
| parity k=6 p=2 | 2 down | 10.0k/s · 3.21ms · 1.33× · 88% | 5.8k/s · 17.89ms · 1.33× · 87% | 134/s · 238.10ms · 1.33× |

With 4 KB cells (embeddings, documents) the picture is the same: point
reads lose 35% with 3 copies and 17% with parity k=4 after one failure;
degraded scans drop 5× with parity against 1.8× with copies. Full output:
`cargo run --release -p diagonal-bench -- failover`.

## Results: rebuilding one lost lane

1 TB per lane, 1 GB/s read and write per lane.

| scheme | data read | read from | onto a dedicated new lane | spread over all survivors |
|---|---|---|---|---|
| 3 copies | 1,000 GB | 4 lanes | 17 min | **4 min** |
| parity k=4 p=2 | 4,000 GB | 7 lanes | 17 min | 10 min |
| parity k=6 p=2 | 6,000 GB | 7 lanes | 17 min | 14 min |

```mermaid
xychart-beta
    title "Busiest lane after 1 failure, point reads (÷ average)"
    x-axis ["3 copies", "parity k=4", "parity k=6"]
    y-axis "imbalance" 0 --> 2.5
    bar [2.11, 1.3, 1.19]
```

```mermaid
xychart-beta
    title "Column scans with 1 lane down (scans/s; healthy = 871)"
    x-axis ["3 copies", "parity k=4", "parity k=6"]
    y-axis "scans/s" 0 --> 900
    bar [538, 187, 233]
```

## Verdict on the four claims

1. **Storage: confirmed.** Parity protects against two failures with 1.33×
   to 1.50× storage instead of 3×. The same machines hold twice as much
   data.
2. **Degraded point reads almost free: confirmed.** Point-read p99 barely
   moves with parity (3.11 → 3.21 ms), even with 54–88% of reads decoding.
3. **Balance after a failure: confirmed.** After one failure, 3 copies push
   the busiest lane to 2.11× the average and lose 35% of point-read
   throughput; parity k=4 stays at 1.30× and loses 17%.
4. **Faster rebuild: rejected.** Decoding reads `k` times more data than
   copying. Onto a dedicated replacement all schemes take 17 min (the new
   lane's write speed is the limit); spread over all survivors, 3 copies
   rebuild in 4 min, parity in 10–14 min. Section 5 is corrected.

And one weakness the design missed:

5. **Degraded column scans collapse with row parity.** To rebuild the lost
   lane's part of one column, row parity must read whole row shards, which
   is as much data as the entire lost lane. Scans drop 4.7× (871 → 187/s)
   with one lane down, against 1.6× for 3 copies.

Absolute point-read throughput is still lower with parity (18.4k/s against
57.6k/s healthy) because of fan-out, as in Phase 0. That is the same
trade-off as before, not a new one.

## Next step

The scan collapse has a known fix: **parity in the column direction as
well**. A parity segment per group of column segments across lanes rebuilds
a lost segment from `k` contiguous segments instead of whole rows. Row
parity then serves point reads and column parity serves scans, which is the
two-direction idea of RAID-DP and EVENODD codes. It costs more storage, so
the measurement to make next is: row + column parity against 3 copies, at
equal storage and at equal protection.
