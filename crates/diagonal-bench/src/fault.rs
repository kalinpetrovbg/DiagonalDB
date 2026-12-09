//! Phase 0d: how each redundancy scheme reads data when lanes are down.
//!
//! Two schemes that both survive any two lane failures:
//!
//! * `Replicated { copies }`: the sharded column store (`k = 1`) with every
//!   shard copied to the next `copies - 1` lanes. Storage: `copies ×`.
//! * `RowParity { k, p }`: a contiguous band. Row `r` keeps its data on lanes
//!   `r .. r + k` and `p` Reed-Solomon parity shards on lanes
//!   `r + k .. r + k + p` (all mod `lanes`). Storage: `1 + p / k`.
//!
//! A plan lists the lane requests one logical read needs, avoiding dead
//! lanes; `None` means the data cannot be read at all.

use std::collections::BTreeMap;

use diagonal_core::{LaneWork, Shape};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Replicated { copies: usize },
    RowParity { k: usize, p: usize },
}

impl Scheme {
    pub fn name(&self) -> String {
        match self {
            Scheme::Replicated { copies } => format!("{copies} copies, k=1"),
            Scheme::RowParity { k, p } => format!("row parity k={k} p={p}"),
        }
    }

    /// Stored bytes divided by user bytes.
    pub fn storage_overhead(&self) -> f64 {
        match *self {
            Scheme::Replicated { copies } => copies as f64,
            Scheme::RowParity { k, p } => 1.0 + p as f64 / k as f64,
        }
    }

    /// How many lane failures every row survives.
    pub fn tolerates(&self) -> usize {
        match *self {
            Scheme::Replicated { copies } => copies - 1,
            Scheme::RowParity { p, .. } => p,
        }
    }

    pub fn validate(&self, shape: Shape) -> Result<(), String> {
        match *self {
            Scheme::Replicated { copies } if copies == 0 || copies > shape.lanes => {
                Err(format!("copies must be 1..={}", shape.lanes))
            }
            Scheme::RowParity { k, p } if k == 0 || k + p > shape.lanes => {
                Err(format!("need 1 <= k and k + p <= {}", shape.lanes))
            }
            _ => Ok(()),
        }
    }
}

/// Cells of one row that a single data or parity shard holds.
fn shard_cells(cols: usize, k: usize) -> usize {
    cols.div_ceil(k)
}

/// The lane requests needed to read the whole of row `r`, and whether the
/// read is degraded (has to decode from parity or use a non-preferred copy).
pub fn row_plan(
    scheme: Scheme,
    shape: Shape,
    r: usize,
    dead: &[bool],
) -> Option<(Vec<LaneWork>, bool)> {
    let n = shape.lanes;
    match scheme {
        Scheme::Replicated { copies } => {
            let shard = r % n;
            let preferred = (r / n) % copies;
            (0..copies)
                .map(|i| (preferred + i) % copies)
                .map(|i| (shard + i) % n)
                .enumerate()
                .find(|&(_, lane)| !dead[lane])
                .map(|(attempt, lane)| {
                    let w = LaneWork {
                        lane,
                        cells: shape.cols,
                        runs: shape.cols,
                    };
                    (vec![w], attempt > 0)
                })
        }
        Scheme::RowParity { k, p } => {
            let cells = shard_cells(shape.cols, k);
            let data: Vec<usize> = (0..k).map(|j| (r + j) % n).collect();
            let parity: Vec<usize> = (0..p).map(|q| (r + k + q) % n).collect();
            let alive_data: Vec<usize> = data.iter().copied().filter(|&l| !dead[l]).collect();
            let missing = k - alive_data.len();
            let alive_parity: Vec<usize> = parity.iter().copied().filter(|&l| !dead[l]).collect();
            if alive_parity.len() < missing {
                return None;
            }
            let lanes = alive_data
                .into_iter()
                .chain(alive_parity.into_iter().take(missing));
            let work = lanes
                .map(|lane| LaneWork {
                    lane,
                    cells,
                    runs: cells,
                })
                .collect();
            Some((work, missing > 0))
        }
    }
}

/// The lane requests needed to scan all of column `c`.
pub fn scan_plan(scheme: Scheme, shape: Shape, c: usize, dead: &[bool]) -> Option<Vec<LaneWork>> {
    let n = shape.lanes;
    let rpl = shape.rows_per_lane();
    let mut per_lane: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    let mut add = |lane: usize, cells: usize, runs: usize| {
        let e = per_lane.entry(lane).or_insert((0, 0));
        e.0 += cells;
        e.1 += runs;
    };
    match scheme {
        Scheme::Replicated { copies } => {
            // Rotating the preferred copy by column makes every lane read exactly one segment.
            for shard in 0..n {
                let preferred = c % copies;
                let lane = (0..copies)
                    .map(|i| (shard + (preferred + i) % copies) % n)
                    .find(|&l| !dead[l])?;
                add(lane, rpl, 1);
            }
        }
        Scheme::RowParity { k, p } => {
            let cells = shard_cells(shape.cols, k);
            for lane in 0..n {
                if !dead[lane] {
                    add(lane, rpl, 1);
                    continue;
                }
                // The rows whose column-c cell lived on `lane` all share one band:
                // it starts at residue `rho`. Rebuild them from k surviving shards
                // of that band; each shard is `cells` column segments of `rpl` rows.
                let rho = (lane + n - c % k) % n;
                let helpers: Vec<usize> = (0..k + p)
                    .map(|j| (rho + j) % n)
                    .filter(|&l| !dead[l])
                    .take(k)
                    .collect();
                if helpers.len() < k {
                    return None;
                }
                for h in helpers {
                    add(h, rpl * cells, cells);
                }
            }
        }
    }
    Some(
        per_lane
            .into_iter()
            .map(|(lane, (cells, runs))| LaneWork { lane, cells, runs })
            .collect(),
    )
}

/// Bytes read from surviving lanes to rebuild one lost lane, in units of the
/// lost lane's own size, and how many lanes the reads are spread over.
pub fn rebuild_read_factor(scheme: Scheme, shape: Shape) -> (f64, usize) {
    match scheme {
        // Each lost shard is copied once from one surviving copy.
        Scheme::Replicated { copies } => (1.0, (2 * (copies - 1)).min(shape.lanes - 1)),
        // Each lost shard is decoded from k surviving shards of its band.
        Scheme::RowParity { k, p } => (k as f64, (2 * (k + p - 1)).min(shape.lanes - 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> Shape {
        Shape::new(64, 16, 8).unwrap()
    }

    fn dead(lanes: &[usize]) -> Vec<bool> {
        let mut d = vec![false; 8];
        for &l in lanes {
            d[l] = true;
        }
        d
    }

    const SCHEMES: [Scheme; 3] = [
        Scheme::Replicated { copies: 3 },
        Scheme::RowParity { k: 4, p: 2 },
        Scheme::RowParity { k: 6, p: 2 },
    ];

    #[test]
    fn every_row_and_column_survives_up_to_the_tolerated_failures() {
        let s = shape();
        for scheme in SCHEMES {
            assert!(scheme.validate(s).is_ok());
            for a in 0..8 {
                for b in a..8 {
                    let d = dead(&[a, b]);
                    for r in 0..s.rows {
                        let (work, _) = row_plan(scheme, s, r, &d)
                            .unwrap_or_else(|| panic!("{scheme:?} row {r} dead {a},{b}"));
                        assert!(work.iter().all(|w| !d[w.lane]));
                    }
                    for c in 0..s.cols {
                        let work = scan_plan(scheme, s, c, &d)
                            .unwrap_or_else(|| panic!("{scheme:?} col {c} dead {a},{b}"));
                        assert!(work.iter().all(|w| !d[w.lane]));
                    }
                }
            }
        }
    }

    #[test]
    fn three_failures_lose_data() {
        let s = shape();
        for scheme in SCHEMES {
            let d = dead(&[0, 1, 2]);
            assert!(
                (0..s.rows).any(|r| row_plan(scheme, s, r, &d).is_none()),
                "{scheme:?}"
            );
        }
    }

    #[test]
    fn healthy_reads_are_not_degraded() {
        let s = shape();
        let d = dead(&[]);
        for scheme in SCHEMES {
            for r in 0..s.rows {
                let (work, degraded) = row_plan(scheme, s, r, &d).unwrap();
                assert!(!degraded);
                let expected = match scheme {
                    Scheme::Replicated { .. } => 1,
                    Scheme::RowParity { k, .. } => k,
                };
                assert_eq!(work.len(), expected);
            }
            for c in 0..s.cols {
                let work = scan_plan(scheme, s, c, &d).unwrap();
                assert_eq!(work.len(), 8, "{scheme:?}: every lane reads one segment");
                assert!(work
                    .iter()
                    .all(|w| w.cells == s.rows_per_lane() && w.runs == 1));
            }
        }
    }

    #[test]
    fn a_parity_read_with_one_dead_lane_still_asks_k_lanes() {
        let s = shape();
        let d = dead(&[2]);
        for r in 0..s.rows {
            let (work, degraded) = row_plan(Scheme::RowParity { k: 4, p: 2 }, s, r, &d).unwrap();
            assert_eq!(work.len(), 4);
            assert_eq!(degraded, (0..4).any(|j| (r + j) % 8 == 2));
        }
    }

    #[test]
    fn storage_and_tolerance() {
        assert_eq!(Scheme::Replicated { copies: 3 }.storage_overhead(), 3.0);
        assert_eq!(Scheme::RowParity { k: 4, p: 2 }.storage_overhead(), 1.5);
        for scheme in SCHEMES {
            assert_eq!(scheme.tolerates(), 2);
        }
    }
}
