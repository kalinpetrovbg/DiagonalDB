//! Phase 0g: a graph stored as an entity × entity matrix.
//!
//! An edge `u → v` is the cell `(row u, column v)` of the adjacency matrix.
//! "Who does `u` point to" is a row slice, "who points to `v`" is a column
//! slice. Real graphs are power-law: a few vertices have a huge share of all
//! edges, in both directions. This module places the edges with several
//! layouts and measures how evenly the lanes share the work of both slices.

use std::fmt;

use diagonal_core::LaneWork;

use crate::workload::{Rng, Zipf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphLayout {
    /// Edges stored with their source vertex (most graph databases).
    BySource,
    /// Edges stored with their destination vertex.
    ByDestination,
    /// Classic 2D grid partitioning: lanes form a `side × side` grid.
    Grid2D,
    /// DiagonalDB banded diagonal: `(u + (v mod k) · lanes/k) mod lanes`.
    Banded(usize),
    /// DiagonalDB pure diagonal: `(u + v) mod lanes`.
    Diagonal,
    /// Every edge on a lane chosen by a hash of `(u, v)` (random vertex cut).
    Hashed,
}

/// SplitMix64 finaliser: spreads the bits of `x` over the whole word.
pub fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A lane for the pair `(a, b)` by hash.
pub fn hash_lane(lanes: usize, a: usize, b: usize) -> usize {
    (mix(((a as u64) << 32) | b as u64) % lanes as u64) as usize
}

impl fmt::Display for GraphLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphLayout::BySource => f.write_str("by source"),
            GraphLayout::ByDestination => f.write_str("by destination"),
            GraphLayout::Grid2D => f.write_str("2D grid"),
            GraphLayout::Banded(k) => write!(f, "banded k={k}"),
            GraphLayout::Diagonal => f.write_str("diagonal"),
            GraphLayout::Hashed => f.write_str("hashed by edge"),
        }
    }
}

pub fn lane_of(layout: GraphLayout, lanes: usize, u: usize, v: usize) -> usize {
    match layout {
        GraphLayout::BySource => u % lanes,
        GraphLayout::ByDestination => v % lanes,
        GraphLayout::Grid2D => {
            let side = (lanes as f64).sqrt() as usize;
            debug_assert_eq!(side * side, lanes, "2D grid needs a square lane count");
            (u % side) * side + v % side
        }
        GraphLayout::Banded(k) => (u + (v % k) * (lanes / k)) % lanes,
        GraphLayout::Diagonal => (u + v) % lanes,
        GraphLayout::Hashed => hash_lane(lanes, u, v),
    }
}

/// A power-law graph: sources and destinations both drawn from a Zipf law.
pub struct Graph {
    pub vertices: usize,
    pub edges: Vec<(u32, u32)>,
}

/// Scatters popularity ranks over vertex ids (bijection for power-of-two `n`).
fn scatter(rank: usize, n: usize, mult: u64) -> usize {
    (rank as u64).wrapping_mul(mult) as usize & (n - 1)
}

const SRC_MULT: u64 = 0x9E37_79B9_7F4A_7C15;
const DST_MULT: u64 = 0xD6E8_FEB8_6659_FD93;

impl Graph {
    pub fn power_law(vertices: usize, edges: usize, s: f64, seed: u64) -> Self {
        assert!(vertices.is_power_of_two());
        let zipf = Zipf::new(vertices, s);
        let mut rng = Rng::new(seed);
        let edges = (0..edges)
            .map(|_| {
                let u = scatter(zipf.sample(&mut rng), vertices, SRC_MULT);
                let v = scatter(zipf.sample(&mut rng), vertices, DST_MULT);
                (u as u32, v as u32)
            })
            .collect();
        Graph { vertices, edges }
    }

    /// The vertex with popularity `rank` as a source / as a destination.
    pub fn source_of_rank(&self, rank: usize) -> usize {
        scatter(rank, self.vertices, SRC_MULT)
    }

    pub fn destination_of_rank(&self, rank: usize) -> usize {
        scatter(rank, self.vertices, DST_MULT)
    }
}

/// Per-vertex, per-lane edge counts for one layout: the work of every row
/// slice (out-edges) and column slice (in-edges).
pub struct Placed {
    lanes: usize,
    out_counts: Vec<u32>,
    in_counts: Vec<u32>,
    pub lane_edges: Vec<u64>,
}

impl Placed {
    pub fn new(graph: &Graph, layout: GraphLayout, lanes: usize) -> Self {
        let mut out_counts = vec![0u32; graph.vertices * lanes];
        let mut in_counts = vec![0u32; graph.vertices * lanes];
        let mut lane_edges = vec![0u64; lanes];
        for &(u, v) in &graph.edges {
            let (u, v) = (u as usize, v as usize);
            let l = lane_of(layout, lanes, u, v);
            out_counts[u * lanes + l] += 1;
            in_counts[v * lanes + l] += 1;
            lane_edges[l] += 1;
        }
        Placed {
            lanes,
            out_counts,
            in_counts,
            lane_edges,
        }
    }

    fn work(&self, counts: &[u32], vertex: usize) -> Vec<LaneWork> {
        let row = &counts[vertex * self.lanes..(vertex + 1) * self.lanes];
        row.iter()
            .enumerate()
            .filter(|(_, &n)| n > 0)
            .map(|(lane, &n)| LaneWork {
                lane,
                cells: n as usize,
                runs: 1,
            })
            .collect()
    }

    /// Lane requests to list the out-neighbours of `u` (a row slice).
    pub fn out_work(&self, u: usize) -> Vec<LaneWork> {
        self.work(&self.out_counts, u)
    }

    /// Lane requests to list the in-neighbours of `v` (a column slice).
    pub fn in_work(&self, v: usize) -> Vec<LaneWork> {
        self.work(&self.in_counts, v)
    }

    /// Edges on the fullest lane divided by the average (storage skew).
    pub fn storage_imbalance(&self) -> f64 {
        let max = *self.lane_edges.iter().max().unwrap_or(&0) as f64;
        let mean = self.lane_edges.iter().sum::<u64>() as f64 / self.lanes as f64;
        if mean > 0.0 {
            max / mean
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUTS: [GraphLayout; 6] = [
        GraphLayout::BySource,
        GraphLayout::ByDestination,
        GraphLayout::Grid2D,
        GraphLayout::Banded(4),
        GraphLayout::Diagonal,
        GraphLayout::Hashed,
    ];

    #[test]
    fn slices_count_every_edge_once() {
        let g = Graph::power_law(1 << 10, 20_000, 1.0, 3);
        for layout in LAYOUTS {
            let p = Placed::new(&g, layout, 16);
            let out: usize = (0..g.vertices)
                .flat_map(|u| p.out_work(u))
                .map(|w| w.cells)
                .sum();
            let inn: usize = (0..g.vertices)
                .flat_map(|v| p.in_work(v))
                .map(|w| w.cells)
                .sum();
            assert_eq!(out, g.edges.len(), "{layout}");
            assert_eq!(inn, g.edges.len(), "{layout}");
        }
    }

    /// The hottest vertex's edges: one lane holds all of them when stored by
    /// source; the diagonal spreads them over every lane, in both directions.
    #[test]
    fn diagonal_spreads_a_hot_vertex_both_ways() {
        let g = Graph::power_law(1 << 12, 100_000, 1.0, 5);
        let hub_out = g.source_of_rank(0);
        let hub_in = g.destination_of_rank(0);
        let share = |w: Vec<LaneWork>| {
            let total: usize = w.iter().map(|x| x.cells).sum();
            w.iter().map(|x| x.cells).max().unwrap() as f64 / total as f64
        };
        let by_src = Placed::new(&g, GraphLayout::BySource, 16);
        let diag = Placed::new(&g, GraphLayout::Diagonal, 16);
        assert_eq!(share(by_src.out_work(hub_out)), 1.0);
        assert!(share(diag.out_work(hub_out)) < 0.2);
        assert!(share(diag.in_work(hub_in)) < 0.2);
        assert_eq!(diag.out_work(hub_out).len(), 16);
    }
}
