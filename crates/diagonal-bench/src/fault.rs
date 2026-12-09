//! Phases 0d and 0e: how each redundancy scheme reads data when lanes are down.
//!
//! All data layouts here use a contiguous band: cell `(r, c)` lives on lane
//! `(r + c % k) % lanes`, so row `r` spans lanes `r .. r + k` and every column
//! has one segment of `rows / lanes` cells on every lane.
//!
//! * `Replicated { copies }`: the sharded column store (`k = 1`) with every
//!   shard copied to the next `copies - 1` lanes. Storage: `copies ×`.
//! * `RowParity { k, p }`: `p` Reed-Solomon parity shards per row, on lanes
//!   `r + k .. r + k + p`. Storage: `1 + p / k`.
//! * `ColParity { k, ks, ps }`: parity in the column direction. Lanes form
//!   groups of `ks`; for every column, the `ks` segments of a group get `ps`
//!   parity segments stored in the next group (rotated by column so no lane
//!   holds all the parity). Storage: `1 + ps / ks`.
//! * `RowColParity { k, p, ks, ps }`: both. Point reads decode along the row,
//!   scans along the column. Storage: `1 + p / k + ps / ks`.
//!
//! A plan lists the lane requests one logical read needs, avoiding dead
//! lanes; `None` means the data cannot be read at all.

use std::collections::BTreeMap;

use diagonal_core::{LaneWork, Shape};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Replicated {
        copies: usize,
    },
    RowParity {
        k: usize,
        p: usize,
    },
    ColParity {
        k: usize,
        ks: usize,
        ps: usize,
    },
    RowColParity {
        k: usize,
        p: usize,
        ks: usize,
        ps: usize,
    },
}

impl Scheme {
    pub fn name(&self) -> String {
        match self {
            Scheme::Replicated { copies } => format!("{copies} copies, k=1"),
            Scheme::RowParity { k, p } => format!("row parity k={k} p={p}"),
            Scheme::ColParity { k, ks, ps } => format!("column parity k={k} ({ks}+{ps})"),
            Scheme::RowColParity { k, p, ks, ps } => {
                format!("row+column parity k={k} p={p} ({ks}+{ps})")
            }
        }
    }

    /// Stored bytes divided by user bytes.
    pub fn storage_overhead(&self) -> f64 {
        match *self {
            Scheme::Replicated { copies } => copies as f64,
            Scheme::RowParity { k, p } => 1.0 + p as f64 / k as f64,
            Scheme::ColParity { ks, ps, .. } => 1.0 + ps as f64 / ks as f64,
            Scheme::RowColParity { k, p, ks, ps } => {
                1.0 + p as f64 / k as f64 + ps as f64 / ks as f64
            }
        }
    }

    /// How many lane failures every cell survives.
    pub fn tolerates(&self) -> usize {
        match *self {
            Scheme::Replicated { copies } => copies - 1,
            Scheme::RowParity { p, .. } => p,
            Scheme::ColParity { ps, .. } => ps,
            Scheme::RowColParity { p, ps, .. } => p.max(ps),
        }
    }

    pub fn validate(&self, shape: Shape) -> Result<(), String> {
        let n = shape.lanes;
        let band = |k: usize| {
            if k == 0 || k > n {
                Err(format!("band width must be 1..={n}"))
            } else {
                Ok(())
            }
        };
        let row = |k: usize, p: usize| {
            band(k)?;
            if k + p > n {
                Err(format!("row parity needs k + p <= {n}"))
            } else {
                Ok(())
            }
        };
        let col = |ks: usize, ps: usize| {
            if ks == 0 || !n.is_multiple_of(ks) || n / ks < 2 || ps == 0 || ps > ks {
                Err(format!(
                    "column parity needs ks to divide {n} into at least 2 groups and 1 <= ps <= ks"
                ))
            } else {
                Ok(())
            }
        };
        match *self {
            Scheme::Replicated { copies } if copies == 0 || copies > n => {
                Err(format!("copies must be 1..={n}"))
            }
            Scheme::Replicated { .. } => Ok(()),
            Scheme::RowParity { k, p } => row(k, p),
            Scheme::ColParity { k, ks, ps } => band(k).and(col(ks, ps)),
            Scheme::RowColParity { k, p, ks, ps } => row(k, p).and(col(ks, ps)),
        }
    }
}

/// Cells of one row that a single data or parity shard holds.
fn shard_cells(cols: usize, k: usize) -> usize {
    cols.div_ceil(k)
}

/// Accumulates lane requests, merging several pieces of work on one lane.
#[derive(Default)]
struct Plan(BTreeMap<usize, (usize, usize)>);

impl Plan {
    fn add(&mut self, lane: usize, cells: usize, runs: usize) {
        let e = self.0.entry(lane).or_insert((0, 0));
        e.0 += cells;
        e.1 += runs;
    }

    fn into_work(self) -> Vec<LaneWork> {
        self.0
            .into_iter()
            .map(|(lane, (cells, runs))| LaneWork { lane, cells, runs })
            .collect()
    }
}

/// Surviving lanes able to rebuild the segment of column `c` stored on `lane`
/// under column parity: `ks` of the group's data lanes and its parity lanes.
fn column_helpers(
    n: usize,
    ks: usize,
    ps: usize,
    lane: usize,
    c: usize,
    dead: &[bool],
) -> Option<Vec<usize>> {
    let start = (lane / ks) * ks;
    let next = (start + ks) % n;
    let helpers: Vec<usize> = (start..start + ks)
        .chain((0..ps).map(|q| next + (c + q) % ks))
        .filter(|&l| !dead[l])
        .take(ks)
        .collect();
    (helpers.len() == ks).then_some(helpers)
}

fn row_parity_row(
    k: usize,
    p: usize,
    shape: Shape,
    r: usize,
    dead: &[bool],
) -> Option<(Vec<LaneWork>, bool)> {
    let n = shape.lanes;
    let cells = shard_cells(shape.cols, k);
    let data: Vec<usize> = (0..k).map(|j| (r + j) % n).collect();
    let parity: Vec<usize> = (0..p).map(|q| (r + k + q) % n).collect();
    let alive_data: Vec<usize> = data.iter().copied().filter(|&l| !dead[l]).collect();
    let missing = k - alive_data.len();
    let alive_parity: Vec<usize> = parity.iter().copied().filter(|&l| !dead[l]).collect();
    if alive_parity.len() < missing {
        return None;
    }
    let work = alive_data
        .into_iter()
        .chain(alive_parity.into_iter().take(missing))
        .map(|lane| LaneWork {
            lane,
            cells,
            runs: cells,
        })
        .collect();
    Some((work, missing > 0))
}

fn column_parity_row(
    k: usize,
    ks: usize,
    ps: usize,
    shape: Shape,
    r: usize,
    dead: &[bool],
) -> Option<(Vec<LaneWork>, bool)> {
    let n = shape.lanes;
    let mut plan = Plan::default();
    let mut degraded = false;
    for j in 0..k {
        let lane = (r + j) % n;
        let cols = (j..shape.cols).step_by(k);
        if !dead[lane] {
            let cells = cols.count();
            if cells > 0 {
                plan.add(lane, cells, cells);
            }
            continue;
        }
        degraded = true;
        // Each missing cell is rebuilt from the cells at the same position in
        // the other segments of its column stripe.
        for c in cols {
            for h in column_helpers(n, ks, ps, lane, c, dead)? {
                plan.add(h, 1, 1);
            }
        }
    }
    Some((plan.into_work(), degraded))
}

fn row_parity_scan(
    k: usize,
    p: usize,
    shape: Shape,
    c: usize,
    dead: &[bool],
) -> Option<Vec<LaneWork>> {
    let n = shape.lanes;
    let rpl = shape.rows_per_lane();
    let cells = shard_cells(shape.cols, k);
    let mut plan = Plan::default();
    for lane in 0..n {
        if !dead[lane] {
            plan.add(lane, rpl, 1);
            continue;
        }
        // The rows whose column-c cell lived on `lane` all share one band
        // starting at residue `rho`. Rebuild them from k surviving shards of
        // that band; each shard is `cells` column segments of `rpl` rows.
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
            plan.add(h, rpl * cells, cells);
        }
    }
    Some(plan.into_work())
}

fn column_parity_scan(
    ks: usize,
    ps: usize,
    shape: Shape,
    c: usize,
    dead: &[bool],
) -> Option<Vec<LaneWork>> {
    let rpl = shape.rows_per_lane();
    let mut plan = Plan::default();
    for lane in 0..shape.lanes {
        if !dead[lane] {
            plan.add(lane, rpl, 1);
            continue;
        }
        for h in column_helpers(shape.lanes, ks, ps, lane, c, dead)? {
            plan.add(h, rpl, 1);
        }
    }
    Some(plan.into_work())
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
        Scheme::RowParity { k, p } => row_parity_row(k, p, shape, r, dead),
        Scheme::ColParity { k, ks, ps } => column_parity_row(k, ks, ps, shape, r, dead),
        Scheme::RowColParity { k, p, ks, ps } => row_parity_row(k, p, shape, r, dead)
            .or_else(|| column_parity_row(k, ks, ps, shape, r, dead)),
    }
}

/// The lane requests needed to scan all of column `c`.
pub fn scan_plan(scheme: Scheme, shape: Shape, c: usize, dead: &[bool]) -> Option<Vec<LaneWork>> {
    let n = shape.lanes;
    let rpl = shape.rows_per_lane();
    match scheme {
        Scheme::Replicated { copies } => {
            // Rotating the preferred copy by column makes every lane read exactly one segment.
            let mut plan = Plan::default();
            for shard in 0..n {
                let preferred = c % copies;
                let lane = (0..copies)
                    .map(|i| (shard + (preferred + i) % copies) % n)
                    .find(|&l| !dead[l])?;
                plan.add(lane, rpl, 1);
            }
            Some(plan.into_work())
        }
        Scheme::RowParity { k, p } => row_parity_scan(k, p, shape, c, dead),
        Scheme::ColParity { ks, ps, .. } => column_parity_scan(ks, ps, shape, c, dead),
        Scheme::RowColParity { k, p, ks, ps } => column_parity_scan(ks, ps, shape, c, dead)
            .or_else(|| row_parity_scan(k, p, shape, c, dead)),
    }
}

/// Bytes read from surviving lanes to rebuild one lost lane, in units of the
/// lost lane's own size, and how many lanes the reads are spread over.
pub fn rebuild_read_factor(scheme: Scheme, shape: Shape) -> (f64, usize) {
    let others = shape.lanes - 1;
    match scheme {
        // Each lost shard is copied once from one surviving copy.
        Scheme::Replicated { copies } => (1.0, (2 * (copies - 1)).min(others)),
        // Each lost shard is decoded from k surviving shards of its band.
        Scheme::RowParity { k, p } => (k as f64, (2 * (k + p - 1)).min(others)),
        // Each lost segment is decoded from ks segments of its stripe.
        Scheme::ColParity { ks, .. } => (ks as f64, (2 * ks - 1).min(others)),
        // Use whichever direction reads less.
        Scheme::RowColParity { k, ks, .. } => (k.min(ks) as f64, others),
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

    const SCHEMES: [Scheme; 5] = [
        Scheme::Replicated { copies: 3 },
        Scheme::RowParity { k: 4, p: 2 },
        Scheme::RowParity { k: 6, p: 2 },
        Scheme::ColParity { k: 4, ks: 4, ps: 2 },
        Scheme::RowColParity {
            k: 4,
            p: 2,
            ks: 4,
            ps: 2,
        },
    ];

    #[test]
    fn every_row_and_column_survives_up_to_the_tolerated_failures() {
        let s = shape();
        for scheme in SCHEMES {
            assert!(scheme.validate(s).is_ok(), "{scheme:?}");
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
                    Scheme::RowParity { k, .. }
                    | Scheme::ColParity { k, .. }
                    | Scheme::RowColParity { k, .. } => k,
                };
                assert_eq!(work.len(), expected, "{scheme:?}");
                // Row parity pads shards to whole cells when k does not divide cols.
                assert!(work.iter().map(|w| w.cells).sum::<usize>() >= s.cols);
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

    /// The point of column parity: one lost segment is rebuilt from `ks`
    /// contiguous segments, not from whole row shards.
    #[test]
    fn column_parity_rebuilds_a_scan_from_ks_segments() {
        let s = shape();
        let rpl = s.rows_per_lane();
        let d = dead(&[2]);
        let cells = |scheme| -> usize {
            scan_plan(scheme, s, 5, &d)
                .unwrap()
                .iter()
                .map(|w| w.cells)
                .sum()
        };
        let col = cells(Scheme::ColParity { k: 4, ks: 4, ps: 2 });
        let row = cells(Scheme::RowParity { k: 4, p: 2 });
        assert_eq!(col, 7 * rpl + 4 * rpl);
        assert_eq!(row, 7 * rpl + 4 * rpl * 4);
    }

    #[test]
    fn column_parity_is_spread_over_the_next_group() {
        // Group 0 = lanes 0..4, its parity lives on lanes 4..8, rotating by column.
        let none = dead(&[]);
        let mut parity_lanes = std::collections::HashSet::new();
        for c in 0..4 {
            let d = dead(&[0]);
            let h = column_helpers(8, 4, 2, 0, c, &d).unwrap();
            assert_eq!(h.len(), 4);
            parity_lanes.extend(h.into_iter().filter(|&l| l >= 4));
            assert!(column_helpers(8, 4, 2, 0, c, &none).is_some());
        }
        assert_eq!(
            parity_lanes.len(),
            4,
            "rotation uses every lane of the next group"
        );
    }

    #[test]
    fn storage_and_tolerance() {
        assert_eq!(Scheme::Replicated { copies: 3 }.storage_overhead(), 3.0);
        assert_eq!(Scheme::RowParity { k: 4, p: 2 }.storage_overhead(), 1.5);
        assert_eq!(
            Scheme::ColParity { k: 4, ks: 4, ps: 2 }.storage_overhead(),
            1.5
        );
        assert_eq!(
            Scheme::RowColParity {
                k: 4,
                p: 2,
                ks: 4,
                ps: 2
            }
            .storage_overhead(),
            2.0
        );
        for scheme in SCHEMES {
            assert_eq!(scheme.tolerates(), 2);
        }
        let s = shape();
        assert!(Scheme::ColParity { k: 4, ks: 8, ps: 2 }
            .validate(s)
            .is_err());
        assert!(Scheme::ColParity { k: 4, ks: 3, ps: 2 }
            .validate(s)
            .is_err());
        assert!(Scheme::ColParity { k: 4, ks: 4, ps: 5 }
            .validate(s)
            .is_err());
    }
}
