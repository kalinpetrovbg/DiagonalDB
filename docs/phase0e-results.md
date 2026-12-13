# Phase 0e: parity in the column direction

[Documentation](README.md) · [Earlier layout studies](README.md#earlier-layout-studies) · [Current engine](phase1-engine.md)

*Date: 2026-12-09 · Code: `ColParity` and `RowColParity` in `crates/diagonal-bench/src/fault.rs`, `parity2` mode*

## Question

Phase 0d showed that parity inside every row protects point reads well but
makes column scans collapse after a failure (4.7× slower), because one lost
column segment can only be rebuilt from whole row shards. Does parity in the
column direction fix that, and what does it cost?

## The two new schemes

Data layout as in Phase 0d: a contiguous band, row `r` on lanes `r..r+k`,
every column with one segment of `rows / lanes` cells on every lane.

- **Column parity** `(ks + ps)`: lanes form groups of `ks`. For every
  column, the `ks` segments of a group get `ps` parity segments, stored in
  the *next* group and rotated by column so the parity is spread over every
  lane of that group. A lost segment is rebuilt from `ks` contiguous
  segments of the same column. Storage `1 + ps/ks`.
- **Row + column parity**: both. Point reads decode along the row, scans
  along the column. Storage `1 + p/k + ps/ks`.

Both survive any two lane failures (8 lanes, groups of 4, 2 parity). 14 bench
tests check readability with any two dead lanes, data loss with three, that a
column-parity scan rebuilds from `ks` segments (11 segment-reads against 23
for row parity), and that parity rotates over the whole next group.

## Results: cluster nodes, 8-byte cells

Throughput · p99 · lane imbalance. Change against the same scheme healthy in
brackets.

| scheme | storage | point reads, 1 down | mixed 1% scans, 1 down | column scans, 1 down | column scans, 2 down |
|---|---|---|---|---|---|
| 3 copies, k=1 | 3.00× | 37.3k/s (−35%) · 3.14ms · 2.11× | 22.2k/s (−37%) · 7.33ms | 538/s (−38%) | 445/s (−49%) |
| row parity k=4 p=2 | 1.50× | 15.3k/s (−17%) · 3.21ms · 1.30× | 8.5k/s (−45%) · 13.20ms | 187/s (−79%) | 105/s (−88%) |
| column parity k=4 (4+2) | 1.50× | 11.3k/s (−39%) · 3.22ms · 1.57× | 9.1k/s (−41%) · 7.40ms | **455/s (−48%)** | 308/s (−65%) |
| row+column parity k=4 | 2.00× | **15.3k/s (−17%)** · 3.21ms · 1.30× | **11.6k/s (−25%)** · 6.90ms | **455/s (−48%)** | 308/s (−65%) |
| column parity k=8 (4+2) | 1.50× | **10.0k/s (0%)** · 3.21ms · 1.14× | 8.3k/s (−8%) · 7.41ms | 455/s (−48%) | 308/s (−65%) |

Healthy reference: 3 copies 57.6k/s point reads, 35.1k/s mixed, 871/s scans;
k=4 schemes 18.4k/s, 15.4k/s and 871/s; k=8 10.0k/s, 9.0k/s and 871/s.
With 4 KB cells the pattern is the same (column parity scans: 34.36 s p99
with one lane down, against 85.90 s for row parity and 31.68 s for 3
copies). Rebuild reads 4× the lost lane for every parity scheme (10 min
spread over survivors, against 4 min for copies), as in Phase 0d.

```mermaid
xychart-beta
    title "Point-read throughput lost with 1 lane down (%)"
    x-axis ["3 copies", "row parity", "column parity", "row+column", "diagonal+column"]
    y-axis "% lost" 0 --> 45
    bar [35, 17, 39, 17, 0]
```

```mermaid
xychart-beta
    title "Column-scan throughput lost with 1 lane down (%)"
    x-axis ["3 copies", "row parity", "column parity", "row+column", "diagonal+column"]
    y-axis "% lost" 0 --> 90
    bar [38, 79, 48, 48, 48]
```

```mermaid
xychart-beta
    title "Storage per user byte"
    x-axis ["3 copies", "row parity", "column parity", "row+column", "diagonal+column"]
    y-axis "×" 0 --> 3.5
    bar [3.0, 1.5, 1.5, 2.0, 1.5]
```

## What the results say

1. **Column parity fixes the scan collapse.** With one lane down, scans run
   at 455/s instead of 187/s with row parity, close to 3 copies (538/s), at
   half their storage. With two lanes down: 308/s against 105/s.
2. **Each direction protects its own kind of read.** Column parity rebuilds
   a missing cell of a point read from `ks` other lanes, one cell each, so
   degraded point reads lose 39% instead of 17%. Row parity is better for
   points, column parity for scans.
3. **Row + column parity gets both**, for 2.0× storage instead of 3×:
   point reads −17%, mixed −25%, scans −48% with one lane down. On the
   mixed workload it degrades less than 3 copies (−25% against −37%).
4. **The pure diagonal with column parity does not notice a failure on
   point reads.** With `k = 8`, every row read already asks every lane. When
   one lane dies, the extra helper reads land on lanes that were being asked
   anyway, spread evenly. Point-read throughput stays at 10.0k/s with one
   lane down and 9.9k/s with two, and p99 does not move (3.21 ms). Three
   copies lose 35–40% in the same test. This is the clearest "new"
   property found so far: **failure-transparent point reads at 1.5×
   storage.**
5. **The healthy-state price is unchanged.** Every parity scheme still pays
   fan-out on healthy point reads (18.4k/s at k=4, 10.0k/s at k=8, against
   57.6k/s for 3 copies of a k=1 layout), as found in Phase 0. Parity does
   not change that trade-off; it decides how gracefully each layout fails.

## What this means for DiagonalDB

The fault-tolerance design is now concrete:

- **Default protection: column parity (4+2), 1.5× storage.** Scans degrade
  like with copies, point reads somewhat more.
- **For point-read-heavy tables: row + column parity, 2.0×.** Best
  degradation of all schemes on point reads and mixed workloads.
- **For tables that must not slow down when a node dies: pure diagonal
  (`k = lanes`) with column parity.** It is slower when healthy but its point
  reads do not change at all during failures, which matters for latency
  targets and for agents that cannot tolerate a sudden slowdown.

The band width `k` therefore now decides three things: healthy latency
versus throughput (Phase 0b), how lane parallelism is used (Phase 0c), and
how visible a failure is (Phase 0e).

## Open

- Rebuild is still 2.5× slower than copying when spread over survivors.
  Regenerating codes (designed to cut rebuild traffic) are the known research
  direction.
- Decoding cost was modelled as a flat 2 µs per degraded read; scans that
  decode 1/8 of a column were not charged CPU for it.
- [Phase 0f](phase0f-results.md) estimates write and parity costs under a separate set of assumptions.

## Reproduce

```powershell
docker run --rm -v ${PWD}:/src -v diagonaldb-target:/target -e CARGO_TARGET_DIR=/target -w /src rust:1-slim cargo run --release -p diagonal-bench -- parity2
```
