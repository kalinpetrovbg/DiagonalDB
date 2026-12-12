//! Names are interned once per axis. A paired matrix uses the row axis for both.
use std::collections::HashMap;

use crate::codec::{corrupt, put_str, put_varint, Reader};
use crate::error::Result;

pub type RowId = u32;
pub type ColumnId = u32;

/// The upper half of the column space is reserved for the sparse
/// disagreement index. No user name can address one of these columns.
pub(crate) const INDEX: ColumnId = 1 << 31;

#[derive(Default)]
pub struct Axis {
    names: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Axis {
    pub fn id(&self, name: &str) -> Option<u32> {
        self.ids.get(name).copied()
    }

    pub fn name(&self, id: u32) -> &str {
        &self.names[id as usize]
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn add(&mut self, name: &str) -> u32 {
        let id = self.names.len() as u32;
        assert!(id < INDEX, "matrix axis exhausted");
        self.names.push(name.to_owned());
        self.ids.insert(name.to_owned(), id);
        id
    }

    /// The catalog written at a seal may already contain names from a
    /// subsequent WAL record. Accept a repeat only if both directions agree.
    pub fn restore(&mut self, id: u32, name: &str) -> Result<()> {
        match self.id(name) {
            Some(old) if old == id => Ok(()),
            None if id < INDEX && id as usize == self.len() => {
                self.add(name);
                Ok(())
            }
            _ => Err(corrupt("name does not match the catalog")),
        }
    }

    fn encode(&self, buf: &mut Vec<u8>) {
        put_varint(buf, self.len() as u64);
        for name in &self.names {
            put_str(buf, name);
        }
    }

    fn decode(r: &mut Reader) -> Result<Self> {
        let mut axis = Self::default();
        for _ in 0..r.usize()? {
            let name = r.str()?;
            axis.restore(axis.len() as u32, &name)?;
        }
        Ok(axis)
    }
}

pub struct Catalog {
    pub rows: Axis,
    /// Absent when the axes share an ID space.
    pub columns: Option<Axis>,
}

impl Catalog {
    pub fn new(paired: bool) -> Self {
        Self {
            rows: Axis::default(),
            columns: (!paired).then(Axis::default),
        }
    }

    pub fn cols(&self) -> &Axis {
        self.columns.as_ref().unwrap_or(&self.rows)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = b"DGC2".to_vec();
        self.rows.encode(&mut buf);
        if let Some(cols) = &self.columns {
            cols.encode(&mut buf);
        }
        buf
    }

    pub fn decode(data: &[u8], paired: bool) -> Result<Self> {
        let mut r = Reader::new(data);
        if r.bytes(4)? != b"DGC2" {
            return Err(corrupt("not a supported catalog"));
        }
        let rows = Axis::decode(&mut r)?;
        let columns = (!paired).then(|| Axis::decode(&mut r)).transpose()?;
        if !r.is_empty() {
            return Err(corrupt("trailing bytes in catalog"));
        }
        Ok(Self { rows, columns })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_round_trips_and_replays() {
        for paired in [false, true] {
            let mut c = Catalog::new(paired);
            c.rows.add("one");
            c.rows.add("two");
            if let Some(cols) = &mut c.columns {
                cols.add("two");
            }
            let mut d = Catalog::decode(&c.encode(), paired).unwrap();
            assert_eq!(d.cols().id("two"), Some(if paired { 1 } else { 0 }));
            assert!(d.rows.restore(0, "one").is_ok());
            assert!(d.rows.restore(0, "another").is_err());
            assert!(d.rows.restore(2, "one").is_err());
            assert!(d.rows.restore(3, "gap").is_err());
        }
    }
}
