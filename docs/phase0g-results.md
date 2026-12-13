# Phase 0g • Power-law adjacency matrix

[Documentation](README.md) · [Earlier layout studies](README.md#earlier-layout-studies) · [Current engine](phase1-engine.md)

This independent simulator experiment uses skewed row and column accesses.
For the effect of a busy agent on contract delivery and recovery, use
the [AgentBench hub fixture](agentbench.md#live-delivery).
These results describe the original five layouts in the simulator. The current
command also reports any additional controls.

A graph with 65,536 vertices and 1,048,576 edges, sources and destinations
both drawn from a Zipf 1.0 law (a few vertices own a large share of edges,
as in social and knowledge graphs). 16 lanes, 32 clients; queries pick
vertices with the same popularity law. Five layouts:

| Layout | Edge `u → v` stored on lane | A row touches | A column touches |
|---|---|---|---|
| by source | `u mod 16` | 1 lane | 16 lanes |
| by destination | `v mod 16` | 16 lanes | 1 lane |
| 2D grid (known technique) | `(u mod 4)·4 + v mod 4` | 4 lanes | 4 lanes |
| banded diagonal, k=4 | `(u + (v mod 4)·4) mod 16` | 4 lanes | 16 lanes |
| diagonal | `(u + v) mod 16` | 16 lanes | 16 lanes |

### In memory (lane = CPU core): the work is the edges themselves

| Layout | Storage skew | Out-edges of popular vertices | In-edges of popular vertices | 50/50, popular | 50/50, uniform |
|---|---|---|---|---|---|
| by source | 2.12× | 161.2k/s · p99 1.75ms · 9.28× | 533.1k/s · p99 108.9µs | 249.0k/s · p99 514.9µs | 7.37M/s |
| by destination | 2.13× | 537.5k/s · p99 106.2µs | 157.9k/s · p99 1.76ms · 9.42× | 247.1k/s · p99 536.1µs | 7.58M/s |
| 2D grid | 1.43× | 470.0k/s · p99 330.0µs · 2.77× | 463.7k/s · p99 338.0µs | 469.9k/s · p99 311.0µs | **10.46M/s** |
| banded k=4 | 1.25× | 476.3k/s · p99 328.7µs | 635.5k/s · p99 100.6µs | 546.2k/s · p99 176.3µs | 7.88M/s |
| **diagonal** | **1.09×** | **655.2k/s · p99 95.2µs · 1.37×** | **648.9k/s · p99 100.0µs** | **654.9k/s · p99 96.1µs** | 6.49M/s |

```mermaid
xychart-beta
    title "Popular vertices, 50/50 out and in: throughput (k ops/s, in memory)"
    x-axis ["by source", "by destination", "2D grid", "banded k=4", "diagonal"]
    y-axis "k ops/s" 0 --> 700
    bar [249, 247, 470, 546, 655]
```

```mermaid
xychart-beta
    title "Popular vertices, 50/50 out and in: p99 latency (µs, in memory)"
    x-axis ["by source", "by destination", "2D grid", "banded k=4", "diagonal"]
    y-axis "p99 µs" 0 --> 600
    bar [515, 536, 311, 176, 96]
```

### Cluster nodes (100 µs per request): the work is the requests

| Layout | Out-edges, popular | In-edges, popular | 50/50, popular | 50/50, uniform |
|---|---|---|---|---|
| by source | 13.4k/s · p99 19.87ms · 5.95× | 9.7k/s · p99 4.10ms | 11.3k/s · p99 8.09ms | 43.0k/s |
| 2D grid | **20.8k/s** · p99 5.98ms | **20.6k/s** · p99 6.12ms | **20.8k/s** · p99 5.69ms | **61.1k/s** |
| diagonal | 10.7k/s · **p99 3.95ms · 1.05×** | 10.7k/s · **p99 3.98ms** | 10.7k/s · **p99 3.95ms** | 37.8k/s |

When both endpoints were popular and per-request costs were small, spreading
an entire neighbourhood over many lanes helped. The grid used fewer requests
and did better when each request was expensive. See the [placement study](phase1f-placement.md)
for the comparison with hashed cells.

```sh
cargo run --release --locked -p diagonal-bench -- graph
```
