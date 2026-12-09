//! Sealed tiles: the immutable on-disk part of one lane.
//!
//! A tile holds the cells one lane received between two seals, grouped by
//! column (a column segment holds its rows in order), so a column read is a
//! contiguous scan. A row index, rebuilt when the tile is loaded, lists the
//! columns each row has in the tile, so a row read needs no scan.
//!
//! File format: `DGT1`, sequence number, segment count, then per segment its
//! column id, row count, row ids (delta varints) and cells; a CRC-32 trailer.

use crate::catalog::{ColumnId, RowId};
use crate::codec::{check_crc, corrupt, put_varint, seal_crc, Reader};
use crate::error::Result;
use crate::value::{decode_cell, encode_cell, Value};

pub struct Segment {
    pub col: ColumnId,
    pub rows: Vec<RowId>,
    /// `None` is a deleted cell (tombstone) that hides older tiles.
    pub values: Vec<Option<Value>>,
}

/// Where one cell of a row sits: its column, segment and position.
#[derive(Clone, Copy)]
struct RowEntry {
    col: ColumnId,
    seg: u32,
    pos: u32,
}

pub struct Tile {
    pub seq: u64,
    segments: Vec<Segment>,
    /// Cells grouped by row, then by column.
    row_index: Vec<RowEntry>,
    /// `row_index[row_start[r]..row_start[r + 1]]` are the cells of row `r`,
    /// so finding a row costs one lookup, not a search.
    row_start: Vec<u32>,
}

impl Tile {
    /// Builds a tile from cells sorted by `(column, row)`.
    pub fn from_sorted(
        seq: u64,
        cells: impl IntoIterator<Item = (ColumnId, RowId, Option<Value>)>,
    ) -> Tile {
        let mut segments: Vec<Segment> = Vec::new();
        for (col, row, value) in cells {
            match segments.last_mut() {
                Some(s) if s.col == col => {
                    debug_assert!(s.rows.last().is_some_and(|&r| r < row));
                    s.rows.push(row);
                    s.values.push(value);
                }
                _ => {
                    debug_assert!(segments.last().is_none_or(|s| s.col < col));
                    segments.push(Segment {
                        col,
                        rows: vec![row],
                        values: vec![value],
                    });
                }
            }
        }
        Tile::with_segments(seq, segments)
    }

    fn with_segments(seq: u64, segments: Vec<Segment>) -> Tile {
        let max_row = segments
            .iter()
            .filter_map(|s| s.rows.last())
            .max()
            .map_or(0, |&r| r as usize + 1);
        // Counting sort by row: segments are in column order, so every row's
        // cells come out in column order too.
        let mut row_start = vec![0u32; max_row + 1];
        for s in &segments {
            for &r in &s.rows {
                row_start[r as usize + 1] += 1;
            }
        }
        for i in 1..row_start.len() {
            row_start[i] += row_start[i - 1];
        }
        let mut fill = row_start.clone();
        let mut row_index = vec![
            RowEntry {
                col: 0,
                seg: 0,
                pos: 0
            };
            *row_start.last().expect("non-empty") as usize
        ];
        for (si, s) in segments.iter().enumerate() {
            for (pos, &r) in s.rows.iter().enumerate() {
                let slot = &mut fill[r as usize];
                row_index[*slot as usize] = RowEntry {
                    col: s.col,
                    seg: si as u32,
                    pos: pos as u32,
                };
                *slot += 1;
            }
        }
        Tile {
            seq,
            segments,
            row_index,
            row_start,
        }
    }

    fn row_entries(&self, row: RowId) -> &[RowEntry] {
        let r = row as usize;
        if r + 1 >= self.row_start.len() {
            return &[];
        }
        &self.row_index[self.row_start[r] as usize..self.row_start[r + 1] as usize]
    }

    /// The cells of `row` in this tile, in column order (`None` = deleted).
    pub fn row_cells(&self, row: RowId) -> impl Iterator<Item = (ColumnId, &Option<Value>)> + '_ {
        self.row_entries(row)
            .iter()
            .map(|e| (e.col, &self.segments[e.seg as usize].values[e.pos as usize]))
    }

    pub fn segment(&self, col: ColumnId) -> Option<&Segment> {
        self.segments
            .binary_search_by_key(&col, |s| s.col)
            .ok()
            .map(|i| &self.segments[i])
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// The cell at `(row, col)`: `None` if this tile does not have it,
    /// `Some(None)` if the tile records its deletion.
    pub fn get(&self, row: RowId, col: ColumnId) -> Option<&Option<Value>> {
        let s = self.segment(col)?;
        let i = s.rows.binary_search(&row).ok()?;
        Some(&s.values[i])
    }

    pub fn cells(&self) -> usize {
        self.row_index.len()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = b"DGT1".to_vec();
        put_varint(&mut buf, self.seq);
        put_varint(&mut buf, self.segments.len() as u64);
        for s in &self.segments {
            put_varint(&mut buf, u64::from(s.col));
            put_varint(&mut buf, s.rows.len() as u64);
            let mut prev = 0u32;
            for &r in &s.rows {
                put_varint(&mut buf, u64::from(r - prev));
                prev = r;
            }
            for v in &s.values {
                encode_cell(v, &mut buf);
            }
        }
        seal_crc(buf)
    }

    pub fn decode(data: &[u8]) -> Result<Tile> {
        let mut r = Reader::new(check_crc(data)?);
        if r.bytes(4)? != b"DGT1" {
            return Err(corrupt("not a tile file"));
        }
        let seq = r.varint()?;
        let n = r.usize()?;
        let mut segments = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            let col = r.u32()?;
            let count = r.usize()?;
            let mut rows = Vec::with_capacity(count.min(1 << 24));
            let mut prev = 0u32;
            for _ in 0..count {
                prev = prev
                    .checked_add(r.u32()?)
                    .ok_or_else(|| corrupt("row id overflow"))?;
                rows.push(prev);
            }
            let mut values = Vec::with_capacity(count.min(1 << 24));
            for _ in 0..count {
                values.push(decode_cell(&mut r)?);
            }
            segments.push(Segment { col, rows, values });
        }
        if !r.is_empty() {
            return Err(corrupt("trailing bytes in tile"));
        }
        Ok(Tile::with_segments(seq, segments))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_round_trips_and_indexes_rows() {
        let cells = vec![
            (1, 0, Some(Value::Int(10))),
            (1, 4, None),
            (1, 8, Some(Value::Str("x".into()))),
            (3, 4, Some(Value::Bool(true))),
        ];
        let tile = Tile::from_sorted(7, cells);
        let back = Tile::decode(&tile.encode()).unwrap();
        assert_eq!(back.seq, 7);
        assert_eq!(back.cells(), 4);
        assert_eq!(back.get(0, 1), Some(&Some(Value::Int(10))));
        assert_eq!(back.get(4, 1), Some(&None));
        assert_eq!(back.get(5, 1), None);
        let row4: Vec<(ColumnId, Option<Value>)> =
            back.row_cells(4).map(|(c, v)| (c, v.clone())).collect();
        assert_eq!(row4, vec![(1, None), (3, Some(Value::Bool(true)))]);
        assert_eq!(back.row_cells(99).count(), 0);
        let mut damaged = tile.encode();
        let mid = damaged.len() / 2;
        damaged[mid] ^= 0x10;
        assert!(Tile::decode(&damaged).is_err());
    }
}
