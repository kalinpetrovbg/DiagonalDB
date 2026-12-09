//! # DiagonalDB core: where does each cell of a table live?
//!
//! A table of `rows x cols` cells is spread over `lanes` independent storage
//! lanes (threads, cores, disks or cluster nodes). This crate defines four
//! placements and the lane-local operations on them:
//!
//! | Layout                | cell `(r, c)` goes to lane | inside the lane            |
//! |-----------------------|----------------------------|----------------------------|
//! | `RowPartitioned`      | `r % lanes`                | row-major                  |
//! | `ColumnarPartitioned` | `r % lanes`                | column segments            |
//! | `ColumnPerLane`       | `c % lanes`                | whole columns              |
//! | `Diagonal`            | `(r + c) % lanes`          | column segments            |
//!
//! `Diagonal` is the DiagonalDB layout. Every lane holds one wrapped diagonal
//! of each tile, so it holds cells of every row *and* every column:
//!
//! ```text
//!         c0  c1  c2  c3
//!   r0 →  L0  L1  L2  L3
//!   r1 →  L1  L2  L3  L0      lane L0 = { r0.c0, r1.c3, r2.c2, r3.c1 }
//!   r2 →  L2  L3  L0  L1
//!   r3 →  L3  L0  L1  L2
//! ```
//!
//! Reading a row fans out to all lanes, and so does scanning a column. Hot
//! rows and hot columns are therefore spread over every lane instead of
//! landing on one. Inside a lane the cells are grouped by column, so a column
//! scan stays a contiguous, compressible read, exactly as in a column store.
//!
//! ## The banded diagonal: one dial from columns to diagonals
//!
//! `Banded(k)` puts cell `(r, c)` on lane `(r + (c % k) * (lanes / k)) % lanes`,
//! so a row spans exactly `k` lanes while a column still spans all of them.
//! `Banded(1)` is `ColumnarPartitioned` and `Banded(lanes)` is `Diagonal`;
//! all three share one implementation here.
//!
//! Addressing is pure arithmetic: no index is needed to find a cell.

use std::fmt;

/// How the cells of a table are placed across lanes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LayoutKind {
    /// Classic distributed row store: rows hash-partitioned, row-major inside a lane.
    RowPartitioned,
    /// Distributed column store (ClickHouse-style shards): rows partitioned, columnar inside a lane.
    ColumnarPartitioned,
    /// Pure vertical partitioning: every column lives entirely on one lane.
    ColumnPerLane,
    /// DiagonalDB: cell `(r, c)` lives on lane `(r + c) % lanes`, columnar inside a lane.
    Diagonal,
    /// DiagonalDB banded diagonal: a row spans `k` lanes (`k` divides `lanes`), columnar inside a lane.
    Banded(usize),
}

impl LayoutKind {
    pub const ALL: [LayoutKind; 4] = [
        LayoutKind::RowPartitioned,
        LayoutKind::ColumnarPartitioned,
        LayoutKind::ColumnPerLane,
        LayoutKind::Diagonal,
    ];

    pub fn name(self) -> String {
        self.to_string()
    }

    /// Band width `k` for the layouts of the banded family, `None` for the others.
    pub fn band(self, lanes: usize) -> Option<usize> {
        match self {
            LayoutKind::ColumnarPartitioned => Some(1),
            LayoutKind::Diagonal => Some(lanes),
            LayoutKind::Banded(k) => Some(k),
            LayoutKind::RowPartitioned | LayoutKind::ColumnPerLane => None,
        }
    }

    /// Checks that this layout can be used with `shape`.
    pub fn validate(self, shape: Shape) -> Result<(), ShapeError> {
        if let LayoutKind::Banded(k) = self {
            if k == 0 || k > shape.lanes || !shape.lanes.is_multiple_of(k) {
                return Err(ShapeError::InvalidBand {
                    band: k,
                    lanes: shape.lanes,
                });
            }
        }
        Ok(())
    }
}

impl fmt::Display for LayoutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutKind::RowPartitioned => f.write_str("row-partitioned"),
            LayoutKind::ColumnarPartitioned => f.write_str("columnar-partitioned"),
            LayoutKind::ColumnPerLane => f.write_str("column-per-lane"),
            LayoutKind::Diagonal => f.write_str("diagonal"),
            LayoutKind::Banded(k) => write!(f, "banded k={k}"),
        }
    }
}

/// Dimensions of a table and the number of lanes it is spread over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub rows: usize,
    pub cols: usize,
    pub lanes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShapeError {
    Empty,
    RowsNotMultipleOfLanes { rows: usize, lanes: usize },
    InvalidBand { band: usize, lanes: usize },
}

impl fmt::Display for ShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShapeError::Empty => f.write_str("rows, cols and lanes must all be greater than zero"),
            ShapeError::RowsNotMultipleOfLanes { rows, lanes } => {
                write!(f, "rows ({rows}) must be a multiple of lanes ({lanes})")
            }
            ShapeError::InvalidBand { band, lanes } => {
                write!(
                    f,
                    "band width ({band}) must be between 1 and lanes ({lanes}) and divide it"
                )
            }
        }
    }
}

impl std::error::Error for ShapeError {}

impl Shape {
    pub fn new(rows: usize, cols: usize, lanes: usize) -> Result<Self, ShapeError> {
        if rows == 0 || cols == 0 || lanes == 0 {
            return Err(ShapeError::Empty);
        }
        if !rows.is_multiple_of(lanes) {
            return Err(ShapeError::RowsNotMultipleOfLanes { rows, lanes });
        }
        Ok(Shape { rows, cols, lanes })
    }

    /// Rows held by each lane in the row-partitioned, columnar-partitioned and diagonal layouts.
    pub fn rows_per_lane(&self) -> usize {
        self.rows / self.lanes
    }
}

/// Physical address of a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub lane: usize,
    pub offset: usize,
}

/// The share of one logical operation that a single lane must perform.
///
/// `cells` is how many cells the lane reads; `runs` is how many separate
/// contiguous ranges those cells form (a seek, a cache miss or a request each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneWork {
    pub lane: usize,
    pub cells: usize,
    pub runs: usize,
}

/// Number of columns `c < cols` with `c % lanes == first`, i.e. `first, first + lanes, ...`.
fn strided_count(cols: usize, lanes: usize, first: usize) -> usize {
    if first >= cols {
        0
    } else {
        (cols - first).div_ceil(lanes)
    }
}

/// Lane of cell `(r, c)` in the banded family with band width `k`.
fn band_lane(n: usize, k: usize, r: usize, c: usize) -> usize {
    (r + (c % k) * (n / k)) % n
}

/// In the banded family with width `k`, the residue `j` (columns `j, j + k, ...`)
/// of row `r` that lives on `lane`, or `None` if row `r` has no cell there.
fn band_residue(n: usize, k: usize, lane: usize, r: usize) -> Option<usize> {
    let step = n / k;
    let d = (lane + n - r % n) % n;
    d.is_multiple_of(step).then_some(d / step)
}

/// Where cell `(r, c)` is stored.
pub fn place(kind: LayoutKind, shape: Shape, r: usize, c: usize) -> Placement {
    debug_assert!(r < shape.rows && c < shape.cols);
    let n = shape.lanes;
    let rpl = shape.rows_per_lane();
    if let Some(k) = kind.band(n) {
        return Placement {
            lane: band_lane(n, k, r, c),
            offset: c * rpl + r / n,
        };
    }
    match kind {
        LayoutKind::RowPartitioned => Placement {
            lane: r % n,
            offset: (r / n) * shape.cols + c,
        },
        LayoutKind::ColumnPerLane => Placement {
            lane: c % n,
            offset: (c / n) * shape.rows + r,
        },
        _ => unreachable!("banded family handled above"),
    }
}

/// Number of cells stored on `lane`.
pub fn lane_len(kind: LayoutKind, shape: Shape, lane: usize) -> usize {
    match kind {
        LayoutKind::ColumnPerLane => strided_count(shape.cols, shape.lanes, lane) * shape.rows,
        _ => shape.rows_per_lane() * shape.cols,
    }
}

/// Lanes involved in reading the whole of row `r`, and their share of the work.
pub fn row_work(kind: LayoutKind, shape: Shape, r: usize) -> Vec<LaneWork> {
    let n = shape.lanes;
    let cols = shape.cols;
    if let Some(band) = kind.band(n) {
        return (0..n)
            .filter_map(|lane| {
                let j = band_residue(n, band, lane, r)?;
                let k = strided_count(cols, band, j);
                (k > 0).then_some(LaneWork {
                    lane,
                    cells: k,
                    runs: k,
                })
            })
            .collect();
    }
    match kind {
        LayoutKind::RowPartitioned => vec![LaneWork {
            lane: r % n,
            cells: cols,
            runs: 1,
        }],
        LayoutKind::ColumnPerLane => (0..n)
            .filter_map(|lane| {
                let k = strided_count(cols, n, lane);
                (k > 0).then_some(LaneWork {
                    lane,
                    cells: k,
                    runs: k,
                })
            })
            .collect(),
        _ => unreachable!("banded family handled above"),
    }
}

/// Lanes involved in scanning the whole of column `c`, and their share of the work.
pub fn column_work(kind: LayoutKind, shape: Shape, c: usize) -> Vec<LaneWork> {
    let n = shape.lanes;
    let rpl = shape.rows_per_lane();
    match kind {
        // A row store cannot read one column alone: each lane streams all of its rows.
        LayoutKind::RowPartitioned => (0..n)
            .map(|lane| LaneWork {
                lane,
                cells: rpl * shape.cols,
                runs: 1,
            })
            .collect(),
        LayoutKind::ColumnarPartitioned | LayoutKind::Diagonal | LayoutKind::Banded(_) => (0..n)
            .map(|lane| LaneWork {
                lane,
                cells: rpl,
                runs: 1,
            })
            .collect(),
        LayoutKind::ColumnPerLane => vec![LaneWork {
            lane: c % n,
            cells: shape.rows,
            runs: 1,
        }],
    }
}

/// A table of `u64` cells materialised in one layout.
pub struct Table {
    kind: LayoutKind,
    shape: Shape,
    lanes: Vec<Vec<u64>>,
}

impl Table {
    /// Builds the table, calling `value(r, c)` once for every cell.
    pub fn build(
        kind: LayoutKind,
        shape: Shape,
        mut value: impl FnMut(usize, usize) -> u64,
    ) -> Self {
        if let Err(e) = kind.validate(shape) {
            panic!("invalid layout {kind} for {shape:?}: {e}");
        }
        let mut lanes: Vec<Vec<u64>> = (0..shape.lanes)
            .map(|lane| vec![0; lane_len(kind, shape, lane)])
            .collect();
        for r in 0..shape.rows {
            for c in 0..shape.cols {
                let p = place(kind, shape, r, c);
                lanes[p.lane][p.offset] = value(r, c);
            }
        }
        Table { kind, shape, lanes }
    }

    pub fn kind(&self) -> LayoutKind {
        self.kind
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    pub fn lane(&self, lane: usize) -> &[u64] {
        &self.lanes[lane]
    }

    pub fn get(&self, r: usize, c: usize) -> u64 {
        let p = place(self.kind, self.shape, r, c);
        self.lanes[p.lane][p.offset]
    }

    /// Writes the cells of row `r` that live on `lane` into `out[c]`.
    /// Cells that live on other lanes are left untouched.
    pub fn lane_read_row(&self, lane: usize, r: usize, out: &mut [u64]) {
        let s = self.shape;
        let n = s.lanes;
        let rpl = s.rows_per_lane();
        let data = &self.lanes[lane];
        if let Some(k) = self.kind.band(n) {
            if let Some(mut c) = band_residue(n, k, lane, r) {
                while c < s.cols {
                    out[c] = data[c * rpl + r / n];
                    c += k;
                }
            }
            return;
        }
        match self.kind {
            LayoutKind::RowPartitioned => {
                if r % n == lane {
                    let base = (r / n) * s.cols;
                    out[..s.cols].copy_from_slice(&data[base..base + s.cols]);
                }
            }
            LayoutKind::ColumnPerLane => {
                let mut c = lane;
                while c < s.cols {
                    out[c] = data[(c / n) * s.rows + r];
                    c += n;
                }
            }
            _ => unreachable!("banded family handled above"),
        }
    }

    /// Partial sum of column `c` over the cells stored on `lane` (wrapping).
    pub fn lane_sum_column(&self, lane: usize, c: usize) -> u64 {
        let s = self.shape;
        let rpl = s.rows_per_lane();
        let data = &self.lanes[lane];
        let sum = |xs: &[u64]| xs.iter().fold(0u64, |a, &x| a.wrapping_add(x));
        match self.kind {
            LayoutKind::RowPartitioned => data
                .iter()
                .skip(c)
                .step_by(s.cols)
                .fold(0u64, |a, &x| a.wrapping_add(x)),
            LayoutKind::ColumnarPartitioned | LayoutKind::Diagonal | LayoutKind::Banded(_) => {
                sum(&data[c * rpl..(c + 1) * rpl])
            }
            LayoutKind::ColumnPerLane => {
                if c % s.lanes == lane {
                    let base = (c / s.lanes) * s.rows;
                    sum(&data[base..base + s.rows])
                } else {
                    0
                }
            }
        }
    }

    /// Reads row `r` by asking every lane that holds part of it.
    pub fn read_row(&self, r: usize) -> Vec<u64> {
        let mut out = vec![0; self.shape.cols];
        for w in row_work(self.kind, self.shape, r) {
            self.lane_read_row(w.lane, r, &mut out);
        }
        out
    }

    /// Sum of column `c` (wrapping), combining the partial sums of every lane.
    pub fn sum_column(&self, c: usize) -> u64 {
        column_work(self.kind, self.shape, c)
            .iter()
            .fold(0u64, |a, w| a.wrapping_add(self.lane_sum_column(w.lane, c)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn value(r: usize, c: usize) -> u64 {
        ((r as u64) << 20 | c as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }

    fn shapes() -> Vec<Shape> {
        let mut v = Vec::new();
        for &(rows, cols, lanes) in &[
            (8, 4, 4),
            (16, 3, 4),
            (12, 7, 4),
            (24, 16, 8),
            (10, 5, 5),
            (6, 1, 3),
            (7, 9, 1),
            (32, 20, 16),
        ] {
            v.push(Shape::new(rows, cols, lanes).unwrap());
        }
        v
    }

    /// The four classic layouts plus every valid band width for this shape.
    fn kinds_for(shape: Shape) -> Vec<LayoutKind> {
        let mut v = LayoutKind::ALL.to_vec();
        v.extend(
            (1..=shape.lanes)
                .filter(|k| shape.lanes.is_multiple_of(*k))
                .map(LayoutKind::Banded),
        );
        v
    }

    #[test]
    fn band_validation() {
        let shape = Shape::new(16, 4, 8).unwrap();
        for k in [1, 2, 4, 8] {
            assert!(LayoutKind::Banded(k).validate(shape).is_ok());
        }
        for k in [0, 3, 5, 16] {
            assert_eq!(
                LayoutKind::Banded(k).validate(shape),
                Err(ShapeError::InvalidBand { band: k, lanes: 8 })
            );
        }
    }

    /// `Banded(1)` is the sharded column store and `Banded(lanes)` the pure
    /// diagonal: one dial, two known end points.
    #[test]
    fn band_end_points_are_columnar_and_diagonal() {
        for shape in shapes() {
            for r in 0..shape.rows {
                for c in 0..shape.cols {
                    assert_eq!(
                        place(LayoutKind::Banded(1), shape, r, c),
                        place(LayoutKind::ColumnarPartitioned, shape, r, c)
                    );
                    assert_eq!(
                        place(LayoutKind::Banded(shape.lanes), shape, r, c),
                        place(LayoutKind::Diagonal, shape, r, c)
                    );
                }
            }
        }
    }

    /// A banded row touches exactly `min(k, cols)` lanes, evenly; a banded
    /// column is still spread evenly over every lane.
    #[test]
    fn band_width_controls_row_fan_out_only() {
        for shape in shapes() {
            for k in (1..=shape.lanes).filter(|k| shape.lanes.is_multiple_of(*k)) {
                let kind = LayoutKind::Banded(k);
                for r in 0..shape.rows {
                    let cells: Vec<usize> =
                        row_work(kind, shape, r).iter().map(|w| w.cells).collect();
                    assert_eq!(cells.len(), k.min(shape.cols), "{kind} {shape:?} row {r}");
                    let (lo, hi) = (cells.iter().min().unwrap(), cells.iter().max().unwrap());
                    assert!(hi - lo <= 1, "{kind} {shape:?} row {r}: {cells:?}");
                }
                for c in 0..shape.cols {
                    let mut per_lane = vec![0usize; shape.lanes];
                    for r in 0..shape.rows {
                        per_lane[place(kind, shape, r, c).lane] += 1;
                    }
                    assert!(
                        per_lane.iter().all(|&n| n == shape.rows_per_lane()),
                        "{kind} {shape:?} column {c}"
                    );
                }
            }
        }
    }

    #[test]
    fn shape_validation() {
        assert_eq!(Shape::new(0, 1, 1), Err(ShapeError::Empty));
        assert_eq!(
            Shape::new(10, 2, 4),
            Err(ShapeError::RowsNotMultipleOfLanes { rows: 10, lanes: 4 })
        );
        assert!(Shape::new(12, 2, 4).is_ok());
    }

    #[test]
    fn placement_is_a_bijection_onto_lane_storage() {
        for shape in shapes() {
            for kind in kinds_for(shape) {
                let mut seen = HashSet::new();
                for r in 0..shape.rows {
                    for c in 0..shape.cols {
                        let p = place(kind, shape, r, c);
                        assert!(p.lane < shape.lanes, "{kind} {shape:?}");
                        assert!(
                            p.offset < lane_len(kind, shape, p.lane),
                            "{kind} {shape:?} ({r},{c})"
                        );
                        assert!(
                            seen.insert((p.lane, p.offset)),
                            "{kind} {shape:?} collision at ({r},{c})"
                        );
                    }
                }
                let total: usize = (0..shape.lanes).map(|l| lane_len(kind, shape, l)).sum();
                assert_eq!(total, shape.rows * shape.cols, "{kind} {shape:?}");
            }
        }
    }

    #[test]
    fn get_read_row_and_sum_column_match_the_logical_table() {
        for shape in shapes() {
            for kind in kinds_for(shape) {
                let t = Table::build(kind, shape, value);
                for r in 0..shape.rows {
                    let expected: Vec<u64> = (0..shape.cols).map(|c| value(r, c)).collect();
                    assert_eq!(t.read_row(r), expected, "{kind} {shape:?} row {r}");
                    for c in 0..shape.cols {
                        assert_eq!(t.get(r, c), value(r, c));
                    }
                }
                for c in 0..shape.cols {
                    let expected = (0..shape.rows).fold(0u64, |a, r| a.wrapping_add(value(r, c)));
                    assert_eq!(t.sum_column(c), expected, "{kind} {shape:?} column {c}");
                }
            }
        }
    }

    #[test]
    fn row_work_matches_where_cells_actually_live() {
        for shape in shapes() {
            for kind in kinds_for(shape) {
                for r in 0..shape.rows {
                    let mut per_lane = vec![0usize; shape.lanes];
                    for c in 0..shape.cols {
                        per_lane[place(kind, shape, r, c).lane] += 1;
                    }
                    let work = row_work(kind, shape, r);
                    for w in &work {
                        assert_eq!(
                            per_lane[w.lane], w.cells,
                            "{kind} {shape:?} row {r} lane {}",
                            w.lane
                        );
                    }
                    let lanes: HashSet<usize> = work.iter().map(|w| w.lane).collect();
                    let expected: HashSet<usize> =
                        (0..shape.lanes).filter(|&l| per_lane[l] > 0).collect();
                    assert_eq!(lanes, expected, "{kind} {shape:?} row {r}");
                }
            }
        }
    }

    #[test]
    fn column_work_covers_every_lane_holding_the_column() {
        for shape in shapes() {
            for kind in kinds_for(shape) {
                for c in 0..shape.cols {
                    let mut holders = HashSet::new();
                    for r in 0..shape.rows {
                        holders.insert(place(kind, shape, r, c).lane);
                    }
                    let lanes: HashSet<usize> =
                        column_work(kind, shape, c).iter().map(|w| w.lane).collect();
                    assert_eq!(lanes, holders, "{kind} {shape:?} column {c}");
                }
            }
        }
    }

    /// The defining property of the diagonal layout: every row and every
    /// column is spread as evenly as possible over the lanes.
    #[test]
    fn diagonal_spreads_every_row_and_every_column_evenly() {
        for shape in shapes() {
            for r in 0..shape.rows {
                let cells: Vec<usize> = row_work(LayoutKind::Diagonal, shape, r)
                    .iter()
                    .map(|w| w.cells)
                    .collect();
                let (lo, hi) = (cells.iter().min().unwrap(), cells.iter().max().unwrap());
                assert!(hi - lo <= 1, "{shape:?} row {r}: {cells:?}");
                assert_eq!(cells.len(), shape.cols.min(shape.lanes));
            }
            for c in 0..shape.cols {
                let mut per_lane = vec![0usize; shape.lanes];
                for r in 0..shape.rows {
                    per_lane[place(LayoutKind::Diagonal, shape, r, c).lane] += 1;
                }
                assert!(
                    per_lane.iter().all(|&k| k == shape.rows_per_lane()),
                    "{shape:?} column {c}"
                );
            }
        }
    }
}
