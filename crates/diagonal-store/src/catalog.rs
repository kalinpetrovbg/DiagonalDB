//! Names of rows (entities) and columns (keys) of the Entity Matrix.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::codec::{corrupt, put_str, put_varint, unzigzag, zigzag, Reader};
use crate::error::Result;
use crate::json::{is_within, parse_path, Seg};

/// Row number of an entity. Assigned in order of first use.
pub type RowId = u32;
/// Column number of a key. Assigned in order of first use.
pub type ColumnId = u32;

/// The five shapes of data an entity can hold. Each key belongs to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Shape {
    /// Top-level fields: `plan`, `balance`.
    Table,
    /// Fields inside documents: `ticket.status`, `profile.tags[0]`.
    Json,
    /// Edges to other entities.
    Graph,
    /// Embeddings.
    Vector,
    /// Values over time.
    History,
}

impl Shape {
    pub const ALL: [Shape; 5] = [
        Shape::Table,
        Shape::Json,
        Shape::Graph,
        Shape::Vector,
        Shape::History,
    ];

    /// Position of the shape in the rotation: entity `r` keeps shape `s` at
    /// offset `s` from its first lane.
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Shape::Table => "table",
            Shape::Json => "json",
            Shape::Graph => "graph",
            Shape::Vector => "vector",
            Shape::History => "history",
        }
    }

    pub fn parse(name: &str) -> Option<Shape> {
        Shape::ALL.into_iter().find(|s| s.name() == name)
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A column of the Entity Matrix.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    /// A field path: `plan`, `profile.address.city`, `ticket.items[0].sku`.
    Field(String),
    /// An edge type and its target entity: the cell `(source, Edge)` is the
    /// edge `source -label-> target`.
    Edge { label: String, target: RowId },
    /// A named embedding; its cell holds the whole vector.
    Vector(String),
    /// One time bucket of a named series (for example a day number).
    Series { name: String, bucket: i64 },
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
            Key::Vector(name) => {
                buf.push(2);
                put_str(buf, name);
            }
            Key::Series { name, bucket } => {
                buf.push(3);
                put_str(buf, name);
                put_varint(buf, zigzag(*bucket));
            }
        }
    }

    /// The shape this key belongs to. A field is part of a table when its
    /// path is a single top-level name, and part of a document otherwise.
    pub fn shape(&self) -> Shape {
        match self {
            Key::Field(path) => {
                let mut escaped = false;
                for c in path.chars() {
                    match c {
                        _ if escaped => escaped = false,
                        '\\' => escaped = true,
                        '.' | '[' => return Shape::Json,
                        _ => {}
                    }
                }
                Shape::Table
            }
            Key::Edge { .. } => Shape::Graph,
            Key::Vector(_) => Shape::Vector,
            Key::Series { .. } => Shape::History,
        }
    }

    pub(crate) fn decode(r: &mut Reader) -> Result<Key> {
        match r.u8()? {
            0 => Ok(Key::Field(r.str()?)),
            1 => Ok(Key::Edge {
                label: r.str()?,
                target: r.u32()?,
            }),
            2 => Ok(Key::Vector(r.str()?)),
            3 => Ok(Key::Series {
                name: r.str()?,
                bucket: unzigzag(r.varint()?),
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
            Key::Vector(name) => write!(f, "vector:{name}"),
            Key::Series { name, bucket } => write!(f, "series:{name}@{bucket}"),
        }
    }
}

/// Maps entity names to row ids and keys to column ids, both ways.
#[derive(Default)]
pub struct Catalog {
    /// All entity names back to back. Reading many names in row order (a
    /// column read returns them) then walks memory sequentially, however
    /// the names were allocated over the life of the process.
    names: String,
    /// `ends[row]` is where the name of `row` ends in `names`.
    ends: Vec<usize>,
    rows: HashMap<String, RowId>,
    keys: Vec<Key>,
    shapes: Vec<Shape>,
    cols: HashMap<Key, ColumnId>,
    /// Field paths in order, to find everything inside a path.
    fields: BTreeMap<String, ColumnId>,
    /// The parsed path of every field column (empty for other keys).
    segs: Vec<Box<[Seg]>>,
}

impl Catalog {
    pub fn row(&self, name: &str) -> Option<RowId> {
        self.rows.get(name).copied()
    }

    pub fn name(&self, row: RowId) -> &str {
        let r = row as usize;
        let start = if r == 0 { 0 } else { self.ends[r - 1] };
        &self.names[start..self.ends[r]]
    }

    pub fn col(&self, key: &Key) -> Option<ColumnId> {
        self.cols.get(key).copied()
    }

    /// The column of the field `path` (in canonical form).
    pub fn field(&self, path: &str) -> Option<ColumnId> {
        self.fields.get(path).copied()
    }

    /// The columns of `root` and of every field inside it.
    pub fn fields_within<'a>(&'a self, root: &'a str) -> impl Iterator<Item = ColumnId> + 'a {
        self.fields
            .range::<str, _>((std::ops::Bound::Included(root), std::ops::Bound::Unbounded))
            .take_while(move |(p, _)| p.starts_with(root))
            .filter(move |(p, _)| is_within(p, root))
            .map(|(_, &c)| c)
    }

    /// The segments of a field column's path; empty for other keys.
    pub fn segs(&self, col: ColumnId) -> &[Seg] {
        &self.segs[col as usize]
    }

    pub fn key(&self, col: ColumnId) -> &Key {
        &self.keys[col as usize]
    }

    pub fn shape(&self, col: ColumnId) -> Shape {
        self.shapes[col as usize]
    }

    pub fn rows_len(&self) -> usize {
        self.ends.len()
    }

    pub fn keys_len(&self) -> usize {
        self.keys.len()
    }

    pub fn add_row(&mut self, name: &str) -> RowId {
        let id = RowId::try_from(self.ends.len()).expect("more than 2^32 entities");
        self.rows.insert(name.to_string(), id);
        self.names.push_str(name);
        self.ends.push(self.names.len());
        id
    }

    pub fn add_key(&mut self, key: Key) -> ColumnId {
        let id = ColumnId::try_from(self.keys.len()).expect("more than 2^32 keys");
        self.cols.insert(key.clone(), id);
        let segs = match &key {
            Key::Field(path) => {
                self.fields.insert(path.clone(), id);
                parse_path(path).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        self.segs.push(segs.into());
        self.shapes.push(key.shape());
        self.keys.push(key);
        id
    }

    /// Replays a row definition from the log. Definitions that the catalog
    /// already has (logged before a seal that did not truncate the log) are
    /// accepted if they agree.
    pub fn restore_row(&mut self, id: RowId, name: &str) -> Result<()> {
        let n = self.ends.len();
        match (id as usize).cmp(&n) {
            std::cmp::Ordering::Less if self.name(id) == name => Ok(()),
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
        put_varint(&mut buf, self.ends.len() as u64);
        for row in 0..self.ends.len() {
            put_str(&mut buf, self.name(row as RowId));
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
        c.add_key(Key::Vector("embedding".into()));
        c.add_key(Key::Series {
            name: "usage".into(),
            bucket: -3,
        });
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
        assert_eq!(d.keys_len(), 4);
        assert_eq!(d.shape(3), Shape::History);
    }

    #[test]
    fn fields_inside_a_path() {
        let mut c = Catalog::default();
        for p in ["a", "a.b", "a[0]", "a.b.c", "ab", "a\\.b", "b.a"] {
            c.add_key(Key::Field(p.into()));
        }
        c.add_key(Key::Vector("a".into()));
        let names = |root: &str| -> Vec<String> {
            c.fields_within(root)
                .map(|col| c.key(col).to_string())
                .collect()
        };
        assert_eq!(
            names("a"),
            ["field:a", "field:a.b", "field:a.b.c", "field:a[0]"]
        );
        assert_eq!(names("a.b"), ["field:a.b", "field:a.b.c"]);
        assert!(names("c").is_empty());
        assert_eq!(c.field("ab"), Some(4));
        assert_eq!(c.field("a.x"), None);
    }

    #[test]
    fn keys_know_their_shape() {
        let field = |p: &str| Key::Field(p.into()).shape();
        assert_eq!(field("plan"), Shape::Table);
        assert_eq!(field("a\\.b"), Shape::Table);
        assert_eq!(field("ticket.status"), Shape::Json);
        assert_eq!(field("tags[0]"), Shape::Json);
        assert_eq!(Key::Vector("e".into()).shape(), Shape::Vector);
        assert_eq!(
            Key::Edge {
                label: "x".into(),
                target: 1
            }
            .shape(),
            Shape::Graph
        );
        for s in Shape::ALL {
            assert_eq!(Shape::parse(s.name()), Some(s));
        }
    }
}
