//! One lane: a memtable of recent cell versions, a frozen memtable while a
//! seal turns it into a tile, and a stack of sealed tiles.
//!
//! Every write is a version stamped with its transaction's commit
//! timestamp. A reader reads at a snapshot: the newest version at or before
//! it, from the memtable, then the frozen memtable, then the tiles (which
//! hold one version per cell, older than every memtable version).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::catalog::{ColumnId, RowId};
use crate::tile::Tile;
use crate::value::Value;

/// A commit timestamp. Recovered cells have timestamp 0.
pub type Ts = u64;

/// The versions of one cell: the newest inline, older ones that running
/// reads may still need behind it. A cell overwritten again and again
/// reuses the space of its older versions, so a write allocates nothing.
#[derive(Clone, Debug)]
pub struct Versions {
    ts: Ts,
    value: Option<Value>,
    /// Older versions, oldest first.
    older: Vec<(Ts, Option<Value>)>,
}

impl Versions {
    pub fn new(ts: Ts, value: Option<Value>) -> Versions {
        Versions {
            ts,
            value,
            older: Vec::new(),
        }
    }

    /// The newest version committed at or before `snap`. `None`: every
    /// version is newer, so the cell reads from the layers below.
    pub fn at(&self, snap: Ts) -> Option<&Option<Value>> {
        if self.ts <= snap {
            return Some(&self.value);
        }
        self.older
            .iter()
            .rev()
            .find(|(ts, _)| *ts <= snap)
            .map(|(_, v)| v)
    }

    pub fn latest(&self) -> &Option<Value> {
        &self.value
    }

    pub fn len(&self) -> usize {
        1 + self.older.len()
    }

    /// Adds a version and drops those that no snapshot at or after
    /// `horizon` can see: everything older than the newest version at or
    /// before the horizon.
    fn push(&mut self, ts: Ts, value: Option<Value>, horizon: Ts) {
        let prev = std::mem::replace(&mut self.value, value);
        self.older.push((std::mem::replace(&mut self.ts, ts), prev));
        if self.ts <= horizon {
            self.older.clear();
        } else if let Some(keep) = self.older.iter().rposition(|(t, _)| *t <= horizon) {
            self.older.drain(..keep);
        }
    }
}

/// Recent cells by `(column, row)`, with an index by `(row, column)`.
#[derive(Default)]
pub struct Mem {
    cells: BTreeMap<(ColumnId, RowId), Versions>,
    rows: BTreeSet<(RowId, ColumnId)>,
}

impl Mem {
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Versions kept, counting every version of every cell.
    pub fn versions(&self) -> usize {
        self.cells.values().map(Versions::len).sum()
    }

    fn has_row(&self, row: RowId) -> bool {
        self.rows
            .range((row, 0)..=(row, ColumnId::MAX))
            .next()
            .is_some()
    }

    /// Adds `(column, value)` of `row` visible at `snap` to `merged`.
    fn row_at<'a>(
        &'a self,
        row: RowId,
        snap: Ts,
        merged: &mut BTreeMap<ColumnId, &'a Option<Value>>,
    ) {
        for &(_, c) in self.rows.range((row, 0)..=(row, ColumnId::MAX)) {
            if let Some(v) = self.cells[&(c, row)].at(snap) {
                merged.insert(c, v);
            }
        }
    }

    fn column_at<'a>(
        &'a self,
        col: ColumnId,
        snap: Ts,
        merged: &mut BTreeMap<RowId, &'a Option<Value>>,
    ) {
        for (&(_, r), vs) in self.cells.range((col, 0)..=(col, RowId::MAX)) {
            if let Some(v) = vs.at(snap) {
                merged.insert(r, v);
            }
        }
    }

    /// The newest version of every cell, as a tile.
    pub fn tile(&self, seq: u64) -> Tile {
        Tile::from_sorted(
            seq,
            self.cells
                .iter()
                .map(|(&(c, r), vs)| (c, r, vs.latest().clone())),
        )
    }
}

#[derive(Default)]
pub struct Lane {
    mem: Mem,
    /// The memtable a running seal is turning into a tile.
    frozen: Option<Arc<Mem>>,
    /// Sealed tiles, oldest first.
    pub tiles: Vec<Arc<Tile>>,
}

impl Lane {
    /// Adds a version of `(row, col)` committed at `ts`.
    pub fn put(&mut self, row: RowId, col: ColumnId, ts: Ts, value: Option<Value>, horizon: Ts) {
        match self.mem.cells.get_mut(&(col, row)) {
            Some(vs) => vs.push(ts, value, horizon),
            None => {
                self.mem.cells.insert((col, row), Versions::new(ts, value));
                self.mem.rows.insert((row, col));
            }
        }
    }

    /// The value at `(row, col)` as of `snap`.
    pub fn get(&self, row: RowId, col: ColumnId, snap: Ts) -> Option<&Value> {
        for mem in [Some(&self.mem), self.frozen.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(v) = mem.cells.get(&(col, row)).and_then(|vs| vs.at(snap)) {
                return v.as_ref();
            }
        }
        self.tiles
            .iter()
            .rev()
            .find_map(|t| t.get(row, col))
            .and_then(Option::as_ref)
    }

    /// Whether `(row, col)` holds a value in its newest version, visible
    /// yet or not. Writers holding the lane ask this.
    pub fn exists(&self, row: RowId, col: ColumnId) -> bool {
        for mem in [Some(&self.mem), self.frozen.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(vs) = mem.cells.get(&(col, row)) {
                return vs.latest().is_some();
            }
        }
        self.tiles
            .iter()
            .rev()
            .find_map(|t| t.get(row, col))
            .is_some_and(Option::is_some)
    }

    /// Appends the cells of `row` held by this lane, as of `snap`. A row
    /// with no recent cells is read from its tile at once. A row with
    /// recent cells only has them copied here; the rest of the read, from
    /// tiles that never change, is returned to finish after the lane is
    /// let go.
    pub fn row(&self, row: RowId, snap: Ts, out: &mut Vec<(ColumnId, Value)>) -> Option<RowRest> {
        let frozen = self.frozen.as_deref().filter(|f| f.has_row(row));
        if frozen.is_none() && !self.mem.has_row(row) {
            match self.tiles.as_slice() {
                [] => return None,
                [t] => {
                    // One tile, nothing to merge, no allocation.
                    out.extend(
                        t.row_cells(row)
                            .filter_map(|(c, v)| v.clone().map(|v| (c, v))),
                    );
                    return None;
                }
                _ => {}
            }
        }
        let mut recent: BTreeMap<ColumnId, &Option<Value>> = BTreeMap::new();
        if let Some(f) = frozen {
            f.row_at(row, snap, &mut recent);
        }
        self.mem.row_at(row, snap, &mut recent);
        Some(RowRest {
            tiles: self.tiles.clone(),
            recent: recent.into_iter().map(|(c, v)| (c, v.clone())).collect(),
        })
    }

    /// What a scan of column `col` needs from this lane as of `snap`: the
    /// tiles, shared, and copies of the recent cells. The lane is held only
    /// while the recent cells are copied; the tiles are scanned after.
    pub fn column_view(&self, col: ColumnId, snap: Ts) -> ColumnView {
        let mut recent: BTreeMap<RowId, &Option<Value>> = BTreeMap::new();
        if let Some(f) = self.frozen.as_deref() {
            f.column_at(col, snap, &mut recent);
        }
        self.mem.column_at(col, snap, &mut recent);
        ColumnView {
            col,
            tiles: self
                .tiles
                .iter()
                .filter(|t| t.segment(col).is_some())
                .cloned()
                .collect(),
            recent: recent.into_iter().map(|(r, v)| (r, v.clone())).collect(),
        }
    }

    /// Every column this lane holds cells of, in order.
    pub fn columns(&self) -> Vec<ColumnId> {
        let mut cols: Vec<ColumnId> = self.mem.cells.keys().map(|&(c, _)| c).collect();
        if let Some(f) = &self.frozen {
            cols.extend(f.cells.keys().map(|&(c, _)| c));
        }
        for t in &self.tiles {
            cols.extend(t.segments().iter().map(|s| s.col));
        }
        cols.sort_unstable();
        cols.dedup();
        cols
    }

    pub fn mem_cells(&self) -> usize {
        self.mem.len()
    }

    pub fn frozen_cells(&self) -> usize {
        self.frozen.as_ref().map_or(0, |f| f.len())
    }

    pub fn mem_versions(&self) -> usize {
        self.mem.versions()
    }

    pub fn tile_cells(&self) -> usize {
        self.tiles.iter().map(|t| t.cells()).sum()
    }

    /// Moves the memtable aside for a seal; new writes go to a fresh one.
    pub fn freeze(&mut self) {
        if !self.mem.is_empty() {
            self.frozen = Some(Arc::new(std::mem::take(&mut self.mem)));
        }
    }

    pub fn frozen(&self) -> Option<Arc<Mem>> {
        self.frozen.clone()
    }

    /// Replaces the frozen memtable with the tile sealed from it.
    pub fn install(&mut self, tile: Option<Arc<Tile>>) {
        self.tiles.extend(tile);
        self.frozen = None;
    }

    /// Where an automatic compaction starts: after the oldest tile while
    /// the newer ones together are smaller than it (size-tiered: small
    /// recent tiles are merged among themselves, and the large base tile is
    /// rewritten only once they have grown as large as it).
    pub fn tail_start(&self) -> usize {
        let base = self.tiles.first().map_or(0, |t| t.cells());
        let tail: usize = self.tiles.iter().skip(1).map(|t| t.cells()).sum();
        usize::from(tail < base)
    }
}

/// The part of a row read that needs no lock: the lane's tiles, shared,
/// and copies of the row's recent cells, which override them.
pub struct RowRest {
    tiles: Vec<Arc<Tile>>,
    recent: Vec<(ColumnId, Option<Value>)>,
}

impl RowRest {
    pub fn finish(self, row: RowId, out: &mut Vec<(ColumnId, Value)>) {
        let mut merged: BTreeMap<ColumnId, Option<Value>> = BTreeMap::new();
        for t in &self.tiles {
            merged.extend(t.row_cells(row).map(|(c, v)| (c, v.clone())));
        }
        merged.extend(self.recent);
        out.extend(merged.into_iter().filter_map(|(c, v)| v.map(|v| (c, v))));
    }
}

/// One lane's share of a column scan, taken at a snapshot.
pub struct ColumnView {
    col: ColumnId,
    tiles: Vec<Arc<Tile>>,
    /// Cells of the memtables, by row; they override the tiles.
    recent: Vec<(RowId, Option<Value>)>,
}

impl ColumnView {
    /// Calls `f` for every live cell, by row.
    pub fn for_each(&self, mut f: impl FnMut(RowId, &Value)) {
        let mut emit = |r: RowId, v: &Option<Value>| {
            if let Some(v) = v {
                f(r, v);
            }
        };
        if self.tiles.len() > 1 {
            let mut merged: BTreeMap<RowId, &Option<Value>> = BTreeMap::new();
            for t in &self.tiles {
                let s = t.segment(self.col).expect("tiles of the column");
                merged.extend(s.rows.iter().copied().zip(&s.values));
            }
            merged.extend(self.recent.iter().map(|(r, v)| (*r, v)));
            for (r, v) in merged {
                emit(r, v);
            }
            return;
        }
        let (rows, values): (&[RowId], &[Option<Value>]) = match self.tiles.first() {
            Some(t) => {
                let s = t.segment(self.col).expect("tiles of the column");
                (&s.rows, &s.values)
            }
            None => (&[], &[]),
        };
        if self.recent.is_empty() {
            // The common case after a seal: one segment, nothing to merge.
            for (r, v) in rows.iter().zip(values) {
                emit(*r, v);
            }
            return;
        }
        // One sorted segment and the sorted recent cells: merge in step.
        let (mut i, mut j) = (0, 0);
        while i < rows.len() || j < self.recent.len() {
            let take_recent = match (rows.get(i), self.recent.get(j)) {
                (Some(&r), Some(&(m, _))) => {
                    if r == m {
                        i += 1;
                    }
                    m <= r
                }
                (None, _) => true,
                (_, None) => false,
            };
            if take_recent {
                let (m, v) = &self.recent[j];
                emit(*m, v);
                j += 1;
            } else {
                emit(rows[i], &values[i]);
                i += 1;
            }
        }
    }
}

/// `tiles` merged into one. Deletions are dropped only when nothing older
/// remains for them to hide (`oldest`).
pub fn merge_tiles(tiles: &[Arc<Tile>], oldest: bool, seq: u64) -> Tile {
    let mut merged: BTreeMap<(ColumnId, RowId), &Option<Value>> = BTreeMap::new();
    for t in tiles {
        for s in t.segments() {
            for (r, v) in s.rows.iter().zip(&s.values) {
                merged.insert((s.col, *r), v);
            }
        }
    }
    Tile::from_sorted(
        seq,
        merged.into_iter().filter_map(|((c, r), v)| match v {
            Some(v) => Some((c, r, Some(v.clone()))),
            None if !oldest => Some((c, r, None)),
            None => None,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_keep_what_snapshots_can_see() {
        let mut vs = Versions::new(5, Some(Value::Int(5)));
        vs.push(8, Some(Value::Int(8)), 6);
        vs.push(9, None, 6);
        // A snapshot at 6 still needs version 5.
        assert_eq!(vs.len(), 3);
        assert_eq!(vs.at(6), Some(&Some(Value::Int(5))));
        assert_eq!(vs.at(8), Some(&Some(Value::Int(8))));
        assert_eq!(vs.at(9), Some(&None));
        assert_eq!(vs.at(4), None);
        // The horizon passes 8: version 5 can go.
        vs.push(12, Some(Value::Int(12)), 8);
        assert_eq!(vs.len(), 3);
        assert_eq!(vs.at(8), Some(&Some(Value::Int(8))));
        // Recovery writes at timestamp 0 with horizon 0: one version.
        let mut vs = Versions::new(0, Some(Value::Int(1)));
        vs.push(0, Some(Value::Int(2)), 0);
        assert_eq!(vs.len(), 1);
        assert_eq!(vs.latest(), &Some(Value::Int(2)));
    }
}
