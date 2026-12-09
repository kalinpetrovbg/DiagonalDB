//! One lane: a memtable of recent cells over a stack of sealed tiles.

use std::collections::{BTreeMap, BTreeSet};

use crate::catalog::{ColumnId, RowId};
use crate::tile::Tile;
use crate::value::Value;

#[derive(Default)]
pub struct Lane {
    /// Recent cells by `(column, row)`; `None` is a deletion.
    mem: BTreeMap<(ColumnId, RowId), Option<Value>>,
    /// The same cells by `(row, column)`, for row reads.
    mem_rows: BTreeSet<(RowId, ColumnId)>,
    /// Sealed tiles, oldest first.
    pub tiles: Vec<Tile>,
}

impl Lane {
    pub fn put(&mut self, row: RowId, col: ColumnId, value: Option<Value>) {
        self.mem.insert((col, row), value);
        self.mem_rows.insert((row, col));
    }

    /// The live value at `(row, col)`: the memtable first, then the newest tile.
    pub fn get(&self, row: RowId, col: ColumnId) -> Option<&Value> {
        if let Some(v) = self.mem.get(&(col, row)) {
            return v.as_ref();
        }
        self.tiles
            .iter()
            .rev()
            .find_map(|t| t.get(row, col))
            .and_then(Option::as_ref)
    }

    /// Appends the live cells of `row` held by this lane.
    pub fn row(&self, row: RowId, out: &mut Vec<(ColumnId, Value)>) {
        if self.mem.is_empty() && self.tiles.len() <= 1 {
            // Fast path: one tile, nothing to merge, no allocation.
            if let Some(t) = self.tiles.first() {
                out.extend(
                    t.row_cells(row)
                        .filter_map(|(c, v)| v.clone().map(|v| (c, v))),
                );
            }
            return;
        }
        let mut merged: BTreeMap<ColumnId, &Option<Value>> = BTreeMap::new();
        for t in &self.tiles {
            merged.extend(t.row_cells(row));
        }
        for &(_, c) in self.mem_rows.range((row, 0)..=(row, ColumnId::MAX)) {
            merged.insert(c, &self.mem[&(c, row)]);
        }
        out.extend(
            merged
                .into_iter()
                .filter_map(|(c, v)| v.clone().map(|v| (c, v))),
        );
    }
    /// Calls `f` for every live cell of column `col` in this lane, by row.
    pub fn column(&self, col: ColumnId, mut f: impl FnMut(RowId, &Value)) {
        let mut mem = self.mem.range((col, 0)..=(col, RowId::MAX)).peekable();
        if self.tiles.len() <= 1 && mem.peek().is_none() {
            // Fast path: one sorted segment, nothing to merge.
            if let Some(s) = self.tiles.first().and_then(|t| t.segment(col)) {
                for (r, v) in s.rows.iter().zip(&s.values) {
                    if let Some(v) = v {
                        f(*r, v);
                    }
                }
            }
            return;
        }
        let mut merged: BTreeMap<RowId, &Option<Value>> = BTreeMap::new();
        for t in &self.tiles {
            if let Some(s) = t.segment(col) {
                for (r, v) in s.rows.iter().zip(&s.values) {
                    merged.insert(*r, v);
                }
            }
        }
        for (&(_, r), v) in mem {
            merged.insert(r, v);
        }
        for (r, v) in merged {
            if let Some(v) = v {
                f(r, v);
            }
        }
    }

    /// Every column this lane holds cells of, in order.
    pub fn columns(&self) -> Vec<ColumnId> {
        let mut cols: Vec<ColumnId> = self.mem.keys().map(|&(c, _)| c).collect();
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

    pub fn tile_cells(&self) -> usize {
        self.tiles.iter().map(Tile::cells).sum()
    }

    /// The memtable as a tile.
    pub fn mem_tile(&self, seq: u64) -> Tile {
        Tile::from_sorted(seq, self.mem.iter().map(|(&(c, r), v)| (c, r, v.clone())))
    }

    pub fn clear_mem(&mut self) {
        self.mem.clear();
        self.mem_rows.clear();
    }

    /// The tiles from `from` on, merged into one. Deletions are dropped
    /// only when nothing older remains for them to hide (`from == 0`).
    pub fn merged_tile(&self, from: usize, seq: u64) -> Tile {
        let mut merged: BTreeMap<(ColumnId, RowId), &Option<Value>> = BTreeMap::new();
        for t in &self.tiles[from..] {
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
                None if from > 0 => Some((c, r, None)),
                None => None,
            }),
        )
    }

    /// Where an automatic compaction starts: after the oldest tile while
    /// the newer ones together are smaller than it (size-tiered: small
    /// recent tiles are merged among themselves, and the large base tile is
    /// rewritten only once they have grown as large as it).
    pub fn tail_start(&self) -> usize {
        let base = self.tiles.first().map_or(0, Tile::cells);
        let tail: usize = self.tiles.iter().skip(1).map(Tile::cells).sum();
        usize::from(tail < base)
    }
}
