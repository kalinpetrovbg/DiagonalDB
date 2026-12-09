//! Names of rows (entities) and columns (keys) of the Entity Matrix.

use std::collections::HashMap;
use std::fmt;

use crate::codec::{corrupt, put_str, put_varint, Reader};
use crate::error::Result;

/// Row number of an entity. Assigned in order of first use.
pub type RowId = u32;
/// Column number of a key. Assigned in order of first use.
pub type ColumnId = u32;

/// A column of the Entity Matrix.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    /// A field path: `plan`, `profile.address.city`, `ticket.items[0].sku`.
    Field(String),
    /// An edge type and its target entity: the cell `(source, Edge)` is the
    /// edge `source -label-> target`.
    Edge { label: String, target: RowId },
}

impl Key {
    pub(crate) fn encode(&self, buf: &mut Vec<u8>) {
        match self {
            Key::Field(path) => {
                buf.push(0);
                put_str(buf, path);
            }
            Key::Edge { label, target } => {
                buf.push(1);
                put_str(buf, label);
                put_varint(buf, u64::from(*target));
            }
        }
    }

    pub(crate) fn decode(r: &mut Reader) -> Result<Key> {
        match r.u8()? {
            0 => Ok(Key::Field(r.str()?)),
            1 => Ok(Key::Edge {
                label: r.str()?,
                target: r.u32()?,
            }),
            _ => Err(corrupt("unknown key tag")),
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Field(path) => write!(f, "field:{path}"),
            Key::Edge { label, target } => write!(f, "edge:{label}:#{target}"),
        }
    }
}

/// Maps entity names to row ids and keys to column ids, both ways.
#[derive(Default)]
pub struct Catalog {
    names: Vec<String>,
    rows: HashMap<String, RowId>,
    keys: Vec<Key>,
    cols: HashMap<Key, ColumnId>,
}

impl Catalog {
    pub fn row(&self, name: &str) -> Option<RowId> {
        self.rows.get(name).copied()
    }

    pub fn name(&self, row: RowId) -> &str {
        &self.names[row as usize]
    }

    pub fn col(&self, key: &Key) -> Option<ColumnId> {
        self.cols.get(key).copied()
    }

    pub fn key(&self, col: ColumnId) -> &Key {
        &self.keys[col as usize]
    }

    pub fn rows_len(&self) -> usize {
        self.names.len()
    }

    pub fn keys_len(&self) -> usize {
        self.keys.len()
    }

    pub fn add_row(&mut self, name: &str) -> RowId {
        let id = RowId::try_from(self.names.len()).expect("more than 2^32 entities");
        self.rows.insert(name.to_string(), id);
        self.names.push(name.to_string());
        id
    }

    pub fn add_key(&mut self, key: Key) -> ColumnId {
        let id = ColumnId::try_from(self.keys.len()).expect("more than 2^32 keys");
        self.cols.insert(key.clone(), id);
        self.keys.push(key);
        id
    }

    /// Replays a row definition from the log. Definitions that the catalog
    /// already has (logged before a seal that did not truncate the log) are
    /// accepted if they agree.
    pub fn restore_row(&mut self, id: RowId, name: &str) -> Result<()> {
        let n = self.names.len();
        match (id as usize).cmp(&n) {
            std::cmp::Ordering::Less if self.names[id as usize] == name => Ok(()),
            std::cmp::Ordering::Equal => {
                self.add_row(name);
                Ok(())
            }
            _ => Err(corrupt("entity id does not match the catalog")),
        }
    }

    pub fn restore_key(&mut self, id: ColumnId, key: Key) -> Result<()> {
        let n = self.keys.len();
        match (id as usize).cmp(&n) {
            std::cmp::Ordering::Less if self.keys[id as usize] == key => Ok(()),
            std::cmp::Ordering::Equal => {
                self.add_key(key);
                Ok(())
            }
            _ => Err(corrupt("key id does not match the catalog")),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = b"DGC1".to_vec();
        put_varint(&mut buf, self.names.len() as u64);
        for name in &self.names {
            put_str(&mut buf, name);
        }
        put_varint(&mut buf, self.keys.len() as u64);
        for key in &self.keys {
            key.encode(&mut buf);
        }
        buf
    }

    pub fn decode(data: &[u8]) -> Result<Catalog> {
        let mut r = Reader::new(data);
        if r.bytes(4)? != b"DGC1" {
            return Err(corrupt("not a catalog file"));
        }
        let mut catalog = Catalog::default();
        for _ in 0..r.usize()? {
            let name = r.str()?;
            catalog.add_row(&name);
        }
        for _ in 0..r.usize()? {
            let key = Key::decode(&mut r)?;
            catalog.add_key(key);
        }
        Ok(catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_round_trips_and_replays() {
        let mut c = Catalog::default();
        let a = c.add_row("customer/1");
        let b = c.add_row("product/9");
        let k = c.add_key(Key::Edge {
            label: "bought".into(),
            target: b,
        });
        c.add_key(Key::Field("plan".into()));
        let d = Catalog::decode(&c.encode()).unwrap();
        assert_eq!(d.row("customer/1"), Some(a));
        assert_eq!(d.name(b), "product/9");
        assert_eq!(d.key(k), c.key(k));
        let mut d = d;
        assert!(d.restore_row(0, "customer/1").is_ok());
        assert!(d.restore_row(0, "someone else").is_err());
        assert!(d.restore_row(5, "gap").is_err());
        assert!(d.restore_row(2, "new").is_ok());
        assert_eq!(d.rows_len(), 3);
    }
}
