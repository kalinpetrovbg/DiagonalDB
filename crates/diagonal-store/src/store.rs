//! The store: the Entity Matrix of one machine, split into diagonal lanes.
//!
//! ```text
//! commit(tx) ──► WAL (one record) ──► versions in the memtables of the lanes
//!                                        │ seal (threshold reached)
//!                                        ▼
//!               one tile per lane + catalog + MANIFEST ──► older WAL files deleted
//! ```
//!
//! The MANIFEST is the commit point of a seal or compaction: it lists the
//! layout, the catalog file and the tiles of every lane. Files it does not
//! list are leftovers of an interrupted seal and are removed on open. The WAL
//! files a seal has not deleted yet are replayed over the tiles on open,
//! oldest first; replaying a record that a seal already covered is
//! harmless, because every cell write is idempotent.
//!
//! # Concurrency
//!
//! A [`Store`] is shared by threads (`&Store` or `Arc<Store>`).
//!
//! **Versions.** Every commit gets a timestamp, and every cell it writes
//! becomes a new version stamped with it; the memtable keeps the versions
//! that running reads may still need. Every read takes a snapshot, the
//! newest timestamp below which all commits have finished, and sees the
//! newest version of each cell at or before it:
//!
//! - **Reads are consistent snapshots**: `row`, `get`, `document` and
//!   `out_edges`, and also the scans `column`, `aggregate`, `nearest`,
//!   `in_edges` and `shape`, see a transaction completely or not at all,
//!   on every lane.
//! - **Readers do not hold writers up**: a read holds a lane only while it
//!   copies that lane's recent cells (a row, or a column's memtable part);
//!   it scans the tiles, which never change, without holding anything.
//! - When `commit` returns, every later read sees the transaction.
//!
//! **Writers.** Every lane has its own lock, so a transaction locks only
//! the lanes its cells live on: writers to different lanes, including
//! writers to different fields of the same entity under a placement that
//! spreads the entity, do not wait for each other. Writes to the same cell
//! get timestamps in the order they are logged.
//!
//! **Seals.** A seal holds commits off only for its cut: it freezes every
//! memtable and sends the log to a new file. It then builds the tiles from
//! the frozen memtables while commits go on into new ones, writes the
//! manifest, and swaps the tiles in once no read is older than the cut.
//! Compactions do not hold commits off at all.
//!
//! Lock order: the seal gate, the catalog, the lanes in ascending order, the
//! log. A transaction that only uses known entities and keys shares the
//! catalog; one that adds names holds it alone.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError,
};
use std::time::Duration;

use crate::catalog::{Catalog, ColumnId, Key, RowId, Shape};
use crate::codec::{check_crc, corrupt, put_str, put_varint, seal_crc, Reader};
use crate::error::{Error, Result};
use crate::executor::Executors;
use crate::json::{
    flatten, is_within, parse_path, path_to_string, unflatten, write_str, write_tree, write_value,
    Json, Seg,
};
use crate::lane::{merge_tiles, ColumnView, Lane, Ts};
use crate::snapshot::{Clock, Readers, Snapshot};
use crate::tile::Tile;
use crate::value::{decode_cell, encode_cell, Value};
use crate::wal::{Durability, Wal};

/// Which lane holds the cell `(row, column)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// `(row + column) mod lanes`: every row and every column spans all lanes.
    Diagonal,
    /// `(row + (column mod k) · lanes/k) mod lanes`: a row spans `k` lanes,
    /// a column still spans all of them.
    Banded(usize),
    /// `row mod lanes`: a row lives on one lane, as in a sharded store.
    ByRow,
    /// The model rotation: entity `r` keeps shape `s` (table, JSON, graph,
    /// vector, history) on lanes `r + s·w .. r + s·w + w − 1` (mod lanes),
    /// the key choosing among the `w`. A row spans `5·w` adjacent lanes and
    /// every lane holds every shape.
    Shapes(usize),
}

impl Placement {
    pub fn lane(self, lanes: usize, row: RowId, col: ColumnId, shape: Shape) -> usize {
        let (r, c) = (row as usize, col as usize);
        match self {
            Placement::Diagonal => (r + c) % lanes,
            Placement::Banded(k) => (r + (c % k) * (lanes / k)) % lanes,
            Placement::ByRow => r % lanes,
            Placement::Shapes(w) => (r + shape.index() * w + c % w) % lanes,
        }
    }

    /// The lanes that may hold cells of `row`.
    pub fn row_lanes(self, lanes: usize, row: RowId) -> Vec<usize> {
        let r = row as usize;
        match self {
            Placement::Diagonal => (0..lanes).collect(),
            Placement::Banded(k) => (0..k).map(|j| (r + j * (lanes / k)) % lanes).collect(),
            Placement::ByRow => vec![r % lanes],
            Placement::Shapes(w) => {
                let mut v: Vec<usize> =
                    (0..Shape::ALL.len() * w).map(|j| (r + j) % lanes).collect();
                v.sort_unstable();
                v.dedup();
                v
            }
        }
    }

    fn validate(self, lanes: usize) -> Result<()> {
        if lanes == 0 || lanes > 4096 {
            return Err(Error::Options("lanes must be between 1 and 4096".into()));
        }
        if self == Placement::Shapes(0) {
            return Err(Error::Options("shape width must be at least 1".into()));
        }
        if let Placement::Banded(k) = self {
            if k == 0 || !lanes.is_multiple_of(k) {
                return Err(Error::Options(format!(
                    "band width {k} must divide the lane count {lanes}"
                )));
            }
        }
        Ok(())
    }

    fn encode(self, buf: &mut Vec<u8>) {
        match self {
            Placement::Diagonal => buf.push(0),
            Placement::ByRow => buf.push(1),
            Placement::Banded(k) => {
                buf.push(2);
                put_varint(buf, k as u64);
            }
            Placement::Shapes(w) => {
                buf.push(3);
                put_varint(buf, w as u64);
            }
        }
    }

    fn decode(r: &mut Reader) -> Result<Placement> {
        match r.u8()? {
            0 => Ok(Placement::Diagonal),
            1 => Ok(Placement::ByRow),
            2 => Ok(Placement::Banded(r.usize()?)),
            3 => Ok(Placement::Shapes(r.usize()?)),
            _ => Err(corrupt("unknown placement")),
        }
    }
}

impl fmt::Display for Placement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Placement::Diagonal => f.write_str("diagonal"),
            Placement::Banded(k) => write!(f, "banded k={k}"),
            Placement::ByRow => f.write_str("by row"),
            Placement::Shapes(w) => write!(f, "shapes w={w}"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Number of lanes. Used only when the store is created.
    pub lanes: usize,
    /// Placement of cells. Used only when the store is created.
    pub placement: Placement,
    /// Seal the memtables into tiles once they hold this many cells.
    /// Writers go on while a seal runs; one that finds the memtables at
    /// twice this size waits for it.
    pub seal_threshold: usize,
    /// Seal once the log holds this many bytes, even if the memtables are
    /// small (many writes to the same cells).
    pub log_limit: u64,
    /// Compact a lane once it has more than this many tiles.
    pub max_tiles: usize,
    /// When a commit is safe: on disk, in the operating system, or buffered.
    pub durability: Durability,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            lanes: 8,
            placement: Placement::Diagonal,
            seal_threshold: 1 << 20,
            log_limit: 64 << 20,
            max_tiles: 8,
            durability: Durability::Sync,
        }
    }
}

enum Op {
    Set {
        entity: String,
        path: String,
        value: Value,
    },
    Doc {
        entity: String,
        path: String,
        doc: Json,
    },
    Remove {
        entity: String,
        path: String,
    },
    Link {
        source: String,
        label: String,
        target: String,
        value: Value,
    },
    Unlink {
        source: String,
        label: String,
        target: String,
    },
    Vector {
        entity: String,
        name: String,
        values: Vec<f32>,
    },
    Record {
        entity: String,
        name: String,
        bucket: i64,
        value: Value,
    },
}

/// A group of writes that commit together, atomically.
#[derive(Default)]
pub struct Tx {
    ops: Vec<Op>,
}

impl Tx {
    pub fn new() -> Tx {
        Tx::default()
    }

    /// Sets the field at `path` (`plan`, `address.city`, `tags[0]`),
    /// replacing whatever was at that path or inside it.
    pub fn set(&mut self, entity: &str, path: &str, value: impl Into<Value>) -> &mut Self {
        self.ops.push(Op::Set {
            entity: entity.into(),
            path: path.into(),
            value: value.into(),
        });
        self
    }

    /// Stores a JSON document at `path`, replacing whatever was there.
    pub fn set_doc(&mut self, entity: &str, path: &str, doc: Json) -> &mut Self {
        self.ops.push(Op::Doc {
            entity: entity.into(),
            path: path.into(),
            doc,
        });
        self
    }

    /// Removes the field at `path` and everything inside it.
    pub fn remove(&mut self, entity: &str, path: &str) -> &mut Self {
        self.ops.push(Op::Remove {
            entity: entity.into(),
            path: path.into(),
        });
        self
    }

    /// Adds the edge `source -label-> target`.
    pub fn link(&mut self, source: &str, label: &str, target: &str) -> &mut Self {
        self.link_with(source, label, target, Value::Null)
    }

    /// Adds an edge that carries a value (a weight, a timestamp, ...).
    pub fn link_with(
        &mut self,
        source: &str,
        label: &str,
        target: &str,
        value: impl Into<Value>,
    ) -> &mut Self {
        self.ops.push(Op::Link {
            source: source.into(),
            label: label.into(),
            target: target.into(),
            value: value.into(),
        });
        self
    }

    pub fn unlink(&mut self, source: &str, label: &str, target: &str) -> &mut Self {
        self.ops.push(Op::Unlink {
            source: source.into(),
            label: label.into(),
            target: target.into(),
        });
        self
    }

    /// Stores an embedding under `name`, replacing the previous one.
    pub fn set_vector(&mut self, entity: &str, name: &str, values: Vec<f32>) -> &mut Self {
        self.ops.push(Op::Vector {
            entity: entity.into(),
            name: name.into(),
            values,
        });
        self
    }

    /// Records the value of the series `name` at time `bucket` (a day
    /// number, an hour number, ...).
    pub fn record(
        &mut self,
        entity: &str,
        name: &str,
        bucket: i64,
        value: impl Into<Value>,
    ) -> &mut Self {
        self.ops.push(Op::Record {
            entity: entity.into(),
            name: name.into(),
            bucket,
            value: value.into(),
        });
        self
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// Everything about one entity (or one shape of it): table fields and
/// documents as one JSON object, outgoing edges by label, embeddings by
/// name, and series by name and time bucket.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityView {
    pub name: String,
    pub fields: Json,
    pub edges: BTreeMap<String, Vec<String>>,
    pub vectors: BTreeMap<String, Vec<f32>>,
    pub history: BTreeMap<String, BTreeMap<i64, Value>>,
}

impl EntityView {
    pub fn to_json(&self) -> Json {
        let edges = self
            .edges
            .iter()
            .map(|(label, targets)| {
                (
                    label.clone(),
                    Json::Array(targets.iter().map(|t| Json::Str(t.clone())).collect()),
                )
            })
            .collect();
        let vectors = self
            .vectors
            .iter()
            .map(|(name, v)| (name.clone(), Json::from(Value::Vector(v.clone()))))
            .collect();
        let history = self
            .history
            .iter()
            .map(|(name, points)| {
                let points = points
                    .iter()
                    .map(|(bucket, v)| (bucket.to_string(), Json::from(v.clone())))
                    .collect();
                (name.clone(), Json::Object(points))
            })
            .collect();
        Json::Object(BTreeMap::from([
            ("id".to_string(), Json::Str(self.name.clone())),
            ("fields".to_string(), self.fields.clone()),
            ("edges".to_string(), Json::Object(edges)),
            ("vectors".to_string(), Json::Object(vectors)),
            ("history".to_string(), Json::Object(history)),
        ]))
    }
}

/// Count, sum, minimum and maximum of the numbers in a column.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Aggregate {
    pub count: u64,
    pub sum: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl Aggregate {
    fn add(&mut self, x: f64) {
        self.count += 1;
        self.sum += x;
        self.min = Some(self.min.map_or(x, |m| m.min(x)));
        self.max = Some(self.max.map_or(x, |m| m.max(x)));
    }

    fn merge(self, o: Aggregate) -> Aggregate {
        let pick = |a: Option<f64>, b: Option<f64>, f: fn(f64, f64) -> f64| match (a, b) {
            (Some(x), Some(y)) => Some(f(x, y)),
            (x, y) => x.or(y),
        };
        Aggregate {
            count: self.count + o.count,
            sum: self.sum + o.sum,
            min: pick(self.min, o.min, f64::min),
            max: pick(self.max, o.max, f64::max),
        }
    }

    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }
}

/// Stripes of the reader registry.
const READER_STRIPES: usize = 16;

#[derive(Clone, Debug)]
pub struct LaneStats {
    /// Cells in the memtables, counting a cell with many versions once.
    pub memtable_cells: usize,
    /// Versions in the memtable that takes writes.
    pub memtable_versions: usize,
    pub sealed_cells: usize,
    pub tiles: usize,
}

#[derive(Clone, Debug)]
pub struct Stats {
    pub entities: usize,
    pub keys: usize,
    pub wal_bytes: u64,
    pub lanes: Vec<LaneStats>,
}

impl Stats {
    /// Cells stored, counting cells not yet merged by compaction once per copy.
    pub fn cells(&self) -> usize {
        self.lanes
            .iter()
            .map(|l| l.memtable_cells + l.sealed_cells)
            .sum()
    }

    /// Cells on the fullest lane divided by the average.
    pub fn imbalance(&self) -> f64 {
        let per: Vec<usize> = self
            .lanes
            .iter()
            .map(|l| l.memtable_cells + l.sealed_cells)
            .collect();
        let mean = per.iter().sum::<usize>() as f64 / per.len() as f64;
        if mean == 0.0 {
            1.0
        } else {
            *per.iter().max().expect("at least one lane") as f64 / mean
        }
    }
}

struct Manifest {
    lanes: usize,
    placement: Placement,
    catalog_seq: u64,
    next_seq: u64,
    tiles: Vec<Vec<u64>>,
}

impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut buf = b"DGM1".to_vec();
        put_varint(&mut buf, self.lanes as u64);
        self.placement.encode(&mut buf);
        put_varint(&mut buf, self.catalog_seq);
        put_varint(&mut buf, self.next_seq);
        for seqs in &self.tiles {
            put_varint(&mut buf, seqs.len() as u64);
            for &s in seqs {
                put_varint(&mut buf, s);
            }
        }
        seal_crc(buf)
    }

    fn decode(data: &[u8]) -> Result<Manifest> {
        let mut r = Reader::new(check_crc(data)?);
        if r.bytes(4)? != b"DGM1" {
            return Err(corrupt("not a manifest"));
        }
        let lanes = r.usize()?;
        let placement = Placement::decode(&mut r)?;
        placement
            .validate(lanes)
            .map_err(|_| corrupt("invalid layout in manifest"))?;
        let catalog_seq = r.varint()?;
        let next_seq = r.varint()?;
        let mut tiles = Vec::with_capacity(lanes);
        for _ in 0..lanes {
            let n = r.usize()?;
            tiles.push((0..n).map(|_| r.varint()).collect::<Result<Vec<_>>>()?);
        }
        if !r.is_empty() {
            return Err(corrupt("trailing bytes in manifest"));
        }
        Ok(Manifest {
            lanes,
            placement,
            catalog_seq,
            next_seq,
            tiles,
        })
    }

    fn read(dir: &Path) -> Result<Option<Manifest>> {
        match fs::read(dir.join("MANIFEST")) {
            Ok(data) => Ok(Some(Manifest::decode(&data)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn write(&self, dir: &Path) -> Result<()> {
        write_synced(&dir.join("MANIFEST"), &self.encode())
    }
}

fn lane_dir(dir: &Path, lane: usize) -> PathBuf {
    dir.join(format!("lane-{lane:03}"))
}

fn tile_file(seq: u64) -> String {
    format!("tile-{seq:010}.dt")
}

fn tile_path(dir: &Path, lane: usize, seq: u64) -> PathBuf {
    lane_dir(dir, lane).join(tile_file(seq))
}

fn catalog_file(seq: u64) -> String {
    format!("catalog-{seq:010}.bin")
}

/// Writes a file under a temporary name, syncs it and renames it into place.
fn write_synced(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        // Makes the rename durable on Linux; directories cannot be opened on Windows.
        if let Ok(d) = File::open(parent) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// The writes of one transaction, resolved to row and column ids.
#[derive(Default)]
struct Batch {
    rows: Vec<(RowId, String)>,
    keys: Vec<(ColumnId, Key)>,
    cells: BTreeMap<(RowId, ColumnId), Option<Value>>,
}

impl Batch {
    fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        put_varint(&mut buf, self.rows.len() as u64);
        for (id, name) in &self.rows {
            put_varint(&mut buf, u64::from(*id));
            put_str(&mut buf, name);
        }
        put_varint(&mut buf, self.keys.len() as u64);
        for (id, key) in &self.keys {
            put_varint(&mut buf, u64::from(*id));
            key.encode(&mut buf);
        }
        put_varint(&mut buf, self.cells.len() as u64);
        for (&(row, col), cell) in &self.cells {
            put_varint(&mut buf, u64::from(row));
            put_varint(&mut buf, u64::from(col));
            encode_cell(cell, &mut buf);
        }
        buf
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.keys.is_empty() && self.cells.is_empty()
    }
}

fn read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(PoisonError::into_inner)
}

/// The catalog as a transaction sees it while it is planned: shared when
/// every name the transaction uses exists, exclusive when it adds names.
enum Cat<'a> {
    Shared(&'a Catalog),
    Exclusive(&'a mut Catalog),
}

impl Cat<'_> {
    fn get(&self) -> &Catalog {
        match self {
            Cat::Shared(c) => c,
            Cat::Exclusive(c) => c,
        }
    }

    /// The row of `name`, added to an exclusive catalog if it is new.
    /// `None`: the name is new and the catalog is shared.
    fn row(&mut self, name: &str, b: &mut Batch) -> Option<RowId> {
        if let Some(id) = self.get().row(name) {
            return Some(id);
        }
        match self {
            Cat::Shared(_) => None,
            Cat::Exclusive(c) => {
                let id = c.add_row(name);
                b.rows.push((id, name.to_string()));
                Some(id)
            }
        }
    }

    fn key(&mut self, key: Key, b: &mut Batch) -> Option<ColumnId> {
        if let Some(id) = self.get().col(&key) {
            return Some(id);
        }
        match self {
            Cat::Shared(_) => None,
            Cat::Exclusive(c) => {
                let id = c.add_key(key.clone());
                b.keys.push((id, key));
                Some(id)
            }
        }
    }
}

/// Deletes, within the batch, the fields of `row` at `segs`, inside it,
/// and at its ancestors (a scalar cannot also have children). Every such
/// column the catalog knows gets a deletion; deletions of cells the row
/// does not have are dropped once the lanes are locked.
fn clear(cat: &Catalog, row: RowId, segs: &[Seg], b: &mut Batch) {
    let root = path_to_string(segs);
    for col in cat.fields_within(&root) {
        b.cells.insert((row, col), None);
    }
    for i in 1..segs.len() {
        if let Some(col) = cat.field(&path_to_string(&segs[..i])) {
            b.cells.insert((row, col), None);
        }
    }
}

/// Resolves a transaction to cells. `None` when it needs a name that a
/// shared catalog does not have: plan again with the catalog held alone.
fn plan(mut cat: Cat<'_>, ops: &[Op]) -> Option<Batch> {
    let mut b = Batch::default();
    for op in ops {
        match op {
            Op::Set {
                entity,
                path,
                value,
            } => {
                let segs = parse_path(path).expect("paths are checked before planning");
                let row = cat.row(entity, &mut b)?;
                clear(cat.get(), row, &segs, &mut b);
                let col = cat.key(Key::Field(path_to_string(&segs)), &mut b)?;
                b.cells.insert((row, col), Some(value.clone()));
            }
            Op::Doc { entity, path, doc } => {
                let segs = parse_path(path).expect("paths are checked before planning");
                let row = cat.row(entity, &mut b)?;
                clear(cat.get(), row, &segs, &mut b);
                let mut leaves = Vec::new();
                flatten(&path_to_string(&segs), doc, &mut leaves);
                for (p, v) in leaves {
                    let col = cat.key(Key::Field(p), &mut b)?;
                    b.cells.insert((row, col), Some(v));
                }
            }
            Op::Remove { entity, path } => {
                let segs = parse_path(path).expect("paths are checked before planning");
                if let Some(row) = cat.get().row(entity) {
                    clear(cat.get(), row, &segs, &mut b);
                }
            }
            Op::Link {
                source,
                label,
                target,
                value,
            } => {
                let s = cat.row(source, &mut b)?;
                let t = cat.row(target, &mut b)?;
                let key = Key::Edge {
                    label: label.clone(),
                    target: t,
                };
                let col = cat.key(key, &mut b)?;
                b.cells.insert((s, col), Some(value.clone()));
            }
            Op::Unlink {
                source,
                label,
                target,
            } => {
                let c = cat.get();
                if let (Some(s), Some(t)) = (c.row(source), c.row(target)) {
                    let key = Key::Edge {
                        label: label.clone(),
                        target: t,
                    };
                    if let Some(col) = c.col(&key) {
                        b.cells.insert((s, col), None);
                    }
                }
            }
            Op::Vector {
                entity,
                name,
                values,
            } => {
                let row = cat.row(entity, &mut b)?;
                let col = cat.key(Key::Vector(name.clone()), &mut b)?;
                b.cells
                    .insert((row, col), Some(Value::Vector(values.clone())));
            }
            Op::Record {
                entity,
                name,
                bucket,
                value,
            } => {
                let row = cat.row(entity, &mut b)?;
                let key = Key::Series {
                    name: name.clone(),
                    bucket: *bucket,
                };
                let col = cat.key(key, &mut b)?;
                b.cells.insert((row, col), Some(value.clone()));
            }
        }
    }
    Some(b)
}

/// Replays one log record into the catalog and the memtables (on open,
/// before the lanes are shared). Recovered cells get timestamp 0.
fn replay(
    catalog: &mut Catalog,
    lanes: &mut [Lane],
    placement: Placement,
    data: &[u8],
) -> Result<()> {
    let mut r = Reader::new(data);
    for _ in 0..r.usize()? {
        let id = r.u32()?;
        let name = r.str()?;
        catalog.restore_row(id, &name)?;
    }
    for _ in 0..r.usize()? {
        let id = r.u32()?;
        let key = Key::decode(&mut r)?;
        catalog.restore_key(id, key)?;
    }
    for _ in 0..r.usize()? {
        let row = r.u32()?;
        let col = r.u32()?;
        let cell = decode_cell(&mut r)?;
        if row as usize >= catalog.rows_len() || col as usize >= catalog.keys_len() {
            return Err(corrupt("log refers to an unknown entity or key"));
        }
        let lane = placement.lane(lanes.len(), row, col, catalog.shape(col));
        lanes[lane].put(row, col, 0, cell, 0);
    }
    if !r.is_empty() {
        return Err(corrupt("trailing bytes in log record"));
    }
    Ok(())
}

/// Builds the view of one entity from its cells.
fn assemble(cat: &Catalog, row: RowId, cells: Vec<(ColumnId, Value)>) -> EntityView {
    let mut leaves: Vec<(&str, Value)> = Vec::new();
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut vectors = BTreeMap::new();
    let mut history: BTreeMap<String, BTreeMap<i64, Value>> = BTreeMap::new();
    for (c, v) in cells {
        match cat.key(c) {
            Key::Field(p) => leaves.push((p, v)),
            Key::Edge { label, target } => edges
                .entry(label.clone())
                .or_default()
                .push(cat.name(*target).to_string()),
            Key::Vector(name) => {
                if let Value::Vector(x) = v {
                    vectors.insert(name.clone(), x);
                }
            }
            Key::Series { name, bucket } => {
                history.entry(name.clone()).or_default().insert(*bucket, v);
            }
        }
    }
    leaves.sort_by(|a, b| a.0.cmp(b.0));
    let fields = if leaves.is_empty() {
        Json::Object(BTreeMap::new())
    } else {
        unflatten(
            leaves
                .into_iter()
                .map(|(p, v)| (parse_path(p).expect("stored paths are valid"), v)),
        )
    };
    for targets in edges.values_mut() {
        targets.sort();
    }
    EntityView {
        name: cat.name(row).to_string(),
        fields,
        edges,
        vectors,
        history,
    }
}

/// Writes `{"key":…,…}` from sorted pairs, each value by `value`.
fn write_object<K: AsRef<str>, V>(
    out: &mut String,
    pairs: impl IntoIterator<Item = (K, V)>,
    mut value: impl FnMut(&mut String, V),
) {
    out.push('{');
    for (i, (k, v)) in pairs.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(out, k.as_ref());
        out.push(':');
        value(out, v);
    }
    out.push('}');
}

/// Writes the JSON of [`EntityView::to_json`] straight from the cells,
/// without building the view or a JSON tree.
fn write_entity(cat: &Catalog, row: RowId, cells: &[(ColumnId, Value)], out: &mut String) {
    let mut leaves: Vec<(&[Seg], &Value)> = Vec::new();
    let mut edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut vectors: BTreeMap<&str, &Value> = BTreeMap::new();
    let mut history: BTreeMap<&str, Vec<(String, &Value)>> = BTreeMap::new();
    for (c, v) in cells {
        match cat.key(*c) {
            Key::Field(_) => leaves.push((cat.segs(*c), v)),
            Key::Edge { label, target } => edges.entry(label).or_default().push(cat.name(*target)),
            Key::Vector(name) => {
                if matches!(v, Value::Vector(_)) {
                    vectors.insert(name, v);
                }
            }
            Key::Series { name, bucket } => {
                history
                    .entry(name)
                    .or_default()
                    .push((bucket.to_string(), v));
            }
        }
    }
    out.push_str("{\"edges\":");
    write_object(out, edges, |out, mut targets| {
        targets.sort_unstable();
        out.push('[');
        for (i, t) in targets.into_iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_str(out, t);
        }
        out.push(']');
    });
    out.push_str(",\"fields\":");
    write_tree(out, &mut leaves);
    out.push_str(",\"history\":");
    write_object(out, history, |out, mut points| {
        // Buckets are object keys, so they sort as text.
        points.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        write_object(out, points, write_value);
    });
    out.push_str(",\"id\":");
    write_str(out, cat.name(row));
    out.push_str(",\"vectors\":");
    write_object(out, vectors, write_value);
    out.push('}');
}

/// The best `k` of `(score, row)`, highest score first.
fn best(mut v: Vec<(f32, RowId)>, k: usize) -> Vec<(f32, RowId)> {
    v.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    v.truncate(k);
    v
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Store {
    dir: Arc<PathBuf>,
    opts: Options,
    lanes_n: usize,
    placement: Placement,
    /// Commits hold it shared; the cut of a seal holds it alone, for as
    /// long as it takes to freeze the memtables and switch the log file.
    gate: RwLock<()>,
    catalog: RwLock<Catalog>,
    lanes: Arc<[RwLock<Lane>]>,
    exec: Executors,
    wal: Wal,
    clock: Clock,
    readers: Readers,
    /// One seal or compaction at a time; they alone change the tiles.
    maint: Mutex<()>,
    /// Cells in the memtables that take writes.
    mem_cells: AtomicUsize,
    next_seq: AtomicU64,
    catalog_seq: AtomicU64,
    poisoned: AtomicBool,
}

impl Store {
    /// Opens the store in `dir`, creating it if needed, and recovers every
    /// committed transaction.
    pub fn open(dir: impl AsRef<Path>, opts: Options) -> Result<Store> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let manifest = match Manifest::read(&dir)? {
            Some(m) => m,
            None => {
                opts.placement.validate(opts.lanes)?;
                let m = Manifest {
                    lanes: opts.lanes,
                    placement: opts.placement,
                    catalog_seq: 0,
                    next_seq: 1,
                    tiles: vec![Vec::new(); opts.lanes],
                };
                m.write(&dir)?;
                m
            }
        };
        let mut catalog = if manifest.catalog_seq == 0 {
            Catalog::default()
        } else {
            let data = fs::read(dir.join(catalog_file(manifest.catalog_seq)))?;
            Catalog::decode(check_crc(&data)?)?
        };
        let mut lanes = Vec::with_capacity(manifest.lanes);
        for (i, seqs) in manifest.tiles.iter().enumerate() {
            let ld = lane_dir(&dir, i);
            fs::create_dir_all(&ld)?;
            let mut lane = Lane::default();
            for &seq in seqs {
                let tile = Tile::decode(&fs::read(tile_path(&dir, i, seq))?)?;
                if tile.seq != seq {
                    return Err(corrupt("tile sequence number mismatch"));
                }
                lane.tiles.push(Arc::new(tile));
            }
            for entry in fs::read_dir(&ld)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !seqs.iter().any(|&s| tile_file(s) == name) {
                    let _ = fs::remove_file(entry.path());
                }
            }
            lanes.push(lane);
        }
        let current_catalog = catalog_file(manifest.catalog_seq);
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale_catalog = name.starts_with("catalog-") && name != current_catalog;
            if stale_catalog || name.ends_with(".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
        let (wal, records) = Wal::open(&dir, opts.durability)?;
        for record in &records {
            replay(&mut catalog, &mut lanes, manifest.placement, record)?;
        }
        let mem_cells = lanes.iter().map(Lane::mem_cells).sum();
        let lanes: Arc<[RwLock<Lane>]> = lanes.into_iter().map(RwLock::new).collect();
        let exec = Executors::start(&lanes)?;
        Ok(Store {
            dir: Arc::new(dir),
            opts,
            lanes_n: manifest.lanes,
            placement: manifest.placement,
            gate: RwLock::new(()),
            catalog: RwLock::new(catalog),
            lanes,
            exec,
            wal,
            clock: Clock::new(),
            readers: Readers::new(READER_STRIPES),
            maint: Mutex::new(()),
            mem_cells: AtomicUsize::new(mem_cells),
            next_seq: AtomicU64::new(manifest.next_seq),
            catalog_seq: AtomicU64::new(manifest.catalog_seq),
            poisoned: AtomicBool::new(false),
        })
    }

    pub fn lanes(&self) -> usize {
        self.lanes_n
    }

    pub fn placement(&self) -> Placement {
        self.placement
    }

    pub fn dir(&self) -> &Path {
        self.dir.as_path()
    }

    fn lane_of(&self, cat: &Catalog, row: RowId, col: ColumnId) -> usize {
        self.placement.lane(self.lanes_n, row, col, cat.shape(col))
    }

    fn check(&self) -> Result<()> {
        if self.poisoned.load(Ordering::Acquire) {
            Err(Error::Poisoned)
        } else {
            Ok(())
        }
    }

    fn poison(&self) {
        self.poisoned.store(true, Ordering::Release);
    }

    /// A snapshot for one read: everything committed before it, nothing
    /// after.
    fn snapshot(&self) -> Snapshot<'_> {
        self.readers.enter(&self.clock)
    }

    /// Commits a transaction: one log record, then a new version of every
    /// cell it writes. Safe to call from many threads at once. When it
    /// returns, every later read sees the transaction. Seals when the
    /// memtables or the log reach their limits.
    pub fn commit(&self, tx: Tx) -> Result<()> {
        self.check()?;
        // Validate first, so a bad path changes nothing.
        for op in &tx.ops {
            match op {
                Op::Set { path, .. } | Op::Doc { path, .. } | Op::Remove { path, .. } => {
                    parse_path(path)?;
                }
                Op::Link { .. } | Op::Unlink { .. } | Op::Vector { .. } | Op::Record { .. } => {}
            }
        }
        let ts = {
            let _gate = read(&self.gate);
            self.check()?;
            let applied = {
                let cat = read(&self.catalog);
                let planned = plan(Cat::Shared(&cat), &tx.ops);
                match planned {
                    Some(b) => self.apply(&cat, b)?,
                    None => {
                        drop(cat);
                        let mut cat = write(&self.catalog);
                        let b = plan(Cat::Exclusive(&mut cat), &tx.ops)
                            .expect("an exclusive catalog plans every operation");
                        self.apply(&cat, b)?
                    }
                }
            };
            match applied {
                Some((ts, end)) => {
                    self.wal.commit(end).inspect_err(|_| self.poison())?;
                    Some(ts)
                }
                None => None,
            }
        };
        if let Some(ts) = ts {
            self.clock.wait(ts);
        }
        self.seal_if_full()
    }

    /// Locks the lanes the batch writes (in ascending order), drops
    /// deletions of cells that do not exist, logs the batch and adds its
    /// versions. Returns the commit timestamp and the end of the log
    /// record, or `None` if nothing was left.
    fn apply(&self, cat: &Catalog, mut b: Batch) -> Result<Option<(Ts, u64)>> {
        let mut ids: Vec<usize> = b
            .cells
            .keys()
            .map(|&(r, c)| self.lane_of(cat, r, c))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut guards: Vec<RwLockWriteGuard<'_, Lane>> =
            ids.iter().map(|&i| write(&self.lanes[i])).collect();
        let slot = |lane: usize| ids.binary_search(&lane).expect("the lane is locked");
        b.cells
            .retain(|&(r, c), v| v.is_some() || guards[slot(self.lane_of(cat, r, c))].exists(r, c));
        if b.is_empty() {
            return Ok(None);
        }
        // The record's number is the commit timestamp: taken under the
        // lanes, so writes to one cell get timestamps in the order they
        // are logged, and without a counter of its own.
        let (end, ts) = self
            .wal
            .append(&b.encode())
            .inspect_err(|_| self.poison())?;
        // Taken under the lanes, so it is fresh and the memtable keeps few
        // versions; an older one would only keep more.
        let horizon = self.readers.horizon(&self.clock);
        let before: usize = guards.iter().map(|g| g.mem_cells()).sum();
        for ((r, c), cell) in b.cells {
            guards[slot(self.lane_of(cat, r, c))].put(r, c, ts, cell, horizon);
        }
        let after: usize = guards.iter().map(|g| g.mem_cells()).sum();
        self.mem_cells.fetch_add(after - before, Ordering::Relaxed);
        // Ended before the lanes are let go: the next writer of these lanes
        // then finds this commit ended, and does not wait for it while the
        // lock's release wakes it.
        self.clock.end(ts);
        Ok(Some((ts, end)))
    }

    /// Writes the log that [`Durability::Buffer`] holds in memory out to
    /// the operating system.
    pub fn flush(&self) -> Result<()> {
        self.check()?;
        let _gate = read(&self.gate);
        self.wal.flush().inspect_err(|_| self.poison())
    }

    fn full(&self, times: usize) -> bool {
        self.mem_cells.load(Ordering::Relaxed) >= self.opts.seal_threshold.saturating_mul(times)
            || self.wal.len() >= self.opts.log_limit.saturating_mul(times as u64)
    }

    /// Seals when a limit is reached. If another thread is sealing, goes
    /// on, unless the memtables have grown to twice the limit meanwhile:
    /// then it waits, so writes cannot outrun seals for long.
    fn seal_if_full(&self) -> Result<()> {
        if !self.full(1) {
            return Ok(());
        }
        let guard = match self.maint.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) if self.full(2) => lock(&self.maint),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        if !self.full(1) {
            return Ok(());
        }
        self.seal_locked(&guard)
    }

    /// Writes every lane's memtable as a new tile, each on its lane's
    /// executor, and deletes the log they came from. Commits go on
    /// meanwhile, into new memtables and a new log file.
    pub fn seal(&self) -> Result<()> {
        self.check()?;
        let guard = lock(&self.maint);
        self.seal_locked(&guard)
    }

    fn seal_locked(&self, maint: &MutexGuard<'_, ()>) -> Result<()> {
        // The cut: with commits held off for a moment, freeze every
        // memtable and send the log to a new file. The frozen memtables
        // hold exactly the records of the older files.
        let (old_logs, cut) = {
            let _gate = write(&self.gate);
            self.check()?;
            if self.mem_cells.load(Ordering::Relaxed) == 0 {
                return Ok(());
            }
            for lane in self.lanes.iter() {
                write(lane).freeze();
            }
            let old = self.wal.rotate().inspect_err(|_| self.poison())?;
            self.mem_cells.store(0, Ordering::Relaxed);
            (old, self.clock.visible())
        };
        // A failure from here on leaves frozen memtables behind: the store
        // stops taking writes, and the next open recovers from the log.
        self.finish_seal(maint, old_logs, cut)
            .inspect_err(|_| self.poison())
    }

    fn finish_seal(
        &self,
        maint: &MutexGuard<'_, ()>,
        old_logs: Vec<PathBuf>,
        cut: Ts,
    ) -> Result<()> {
        let seq = self.next_seq.load(Ordering::Relaxed);
        let dir = Arc::clone(&self.dir);
        let built = self.exec.run(move |i, lane| -> Result<Option<Arc<Tile>>> {
            let Some(frozen) = read(lane).frozen() else {
                return Ok(None);
            };
            let tile = frozen.tile(seq);
            write_synced(&tile_path(&dir, i, seq), &tile.encode())?;
            Ok(Some(Arc::new(tile)))
        });
        // On error the new files are not in the manifest; the next open removes them.
        let tiles = built.into_iter().collect::<Result<Vec<_>>>()?;
        // The catalog as of now: it may name entities and keys of commits
        // after the cut, which their log records name again.
        write_synced(
            &self.dir.join(catalog_file(seq)),
            &seal_crc(read(&self.catalog).encode()),
        )?;
        Manifest {
            lanes: self.lanes_n,
            placement: self.placement,
            catalog_seq: seq,
            next_seq: seq + 1,
            tiles: self
                .lanes
                .iter()
                .zip(&tiles)
                .map(|(l, t)| {
                    read(l)
                        .tiles
                        .iter()
                        .map(|x| x.seq)
                        .chain(t.as_ref().map(|t| t.seq))
                        .collect()
                })
                .collect(),
        }
        .write(&self.dir)?;
        // The manifest is the commit point: from here on the seal has
        // happened. A tile holds only the newest version of each cell, so
        // it replaces a frozen memtable once no read is older than the
        // cut. Reads are short, so this waits microseconds.
        while self.readers.horizon(&self.clock) < cut {
            std::thread::sleep(Duration::from_micros(20));
        }
        for (lane, tile) in self.lanes.iter().zip(tiles) {
            write(lane).install(tile);
        }
        self.next_seq.store(seq + 1, Ordering::Relaxed);
        let old_catalog = self.catalog_seq.swap(seq, Ordering::Relaxed);
        if old_catalog != 0 {
            let _ = fs::remove_file(self.dir.join(catalog_file(old_catalog)));
        }
        self.wal.remove(&old_logs);
        if self
            .lanes
            .iter()
            .any(|l| read(l).tiles.len() > self.opts.max_tiles)
        {
            self.compact_locked(maint, false)?;
        }
        Ok(())
    }

    /// Merges the tiles of every lane that has more than one into a single
    /// tile, dropping deleted and overwritten cells. Reads and commits go
    /// on meanwhile.
    pub fn compact(&self) -> Result<()> {
        self.check()?;
        let guard = lock(&self.maint);
        self.compact_locked(&guard, true)
    }

    /// `full`: every lane with two or more tiles is merged into one tile.
    /// Otherwise only lanes over `max_tiles` are compacted, size-tiered
    /// ([`Lane::tail_start`]).
    fn compact_locked(&self, _maint: &MutexGuard<'_, ()>, full: bool) -> Result<()> {
        let seq = self.next_seq.load(Ordering::Relaxed);
        let dir = Arc::clone(&self.dir);
        let max_tiles = self.opts.max_tiles;
        let built = self
            .exec
            .run(move |i, lane| -> Result<Option<(usize, Arc<Tile>)>> {
                let (tiles, from) = {
                    let lane = read(lane);
                    let n = lane.tiles.len();
                    if n < 2 || (!full && n <= max_tiles) {
                        return Ok(None);
                    }
                    let from = if full { 0 } else { lane.tail_start() };
                    (lane.tiles.clone(), from)
                };
                let tile = merge_tiles(&tiles[from..], from == 0, seq);
                write_synced(&tile_path(&dir, i, seq), &tile.encode())?;
                Ok(Some((from, Arc::new(tile))))
            });
        let merged = built.into_iter().collect::<Result<Vec<_>>>()?;
        if merged.iter().all(Option::is_none) {
            return Ok(());
        }
        Manifest {
            lanes: self.lanes_n,
            placement: self.placement,
            catalog_seq: self.catalog_seq.load(Ordering::Relaxed),
            next_seq: seq + 1,
            tiles: self
                .lanes
                .iter()
                .zip(&merged)
                .map(|(l, m)| {
                    let l = read(l);
                    match m {
                        Some((from, t)) => l.tiles[..*from]
                            .iter()
                            .map(|x| x.seq)
                            .chain([t.seq])
                            .collect(),
                        None => l.tiles.iter().map(|x| x.seq).collect(),
                    }
                })
                .collect(),
        }
        .write(&self.dir)?;
        for (i, (lane, m)) in self.lanes.iter().zip(merged).enumerate() {
            if let Some((from, t)) = m {
                let old = {
                    let mut lane = write(lane);
                    let old = lane.tiles.split_off(from);
                    lane.tiles.push(t);
                    old
                };
                // Scans still holding the old tiles keep them in memory.
                for o in old {
                    let _ = fs::remove_file(tile_path(&self.dir, i, o.seq));
                }
            }
        }
        self.next_seq.store(seq + 1, Ordering::Relaxed);
        Ok(())
    }

    /// The live cells of `row` as of `snap`, one lane at a time.
    fn row_cells(&self, row: RowId, snap: Ts) -> Vec<(ColumnId, Value)> {
        let mut out = Vec::new();
        for i in self.placement.row_lanes(self.lanes_n, row) {
            let rest = read(&self.lanes[i]).row(row, snap, &mut out);
            if let Some(rest) = rest {
                rest.finish(row, &mut out);
            }
        }
        out
    }

    /// Runs `f` over the column `col` of every lane as of `snap`, on the
    /// lanes' executors. Each lane is held only while its recent cells are
    /// copied.
    fn on_column<T, F>(&self, col: ColumnId, snap: Ts, f: F) -> Vec<T>
    where
        T: Send + 'static,
        F: Fn(&ColumnView) -> T + Send + Sync + 'static,
    {
        self.exec.run(move |_, lane| {
            let view = read(lane).column_view(col, snap);
            f(&view)
        })
    }

    /// The value at one field path of one entity.
    pub fn get(&self, entity: &str, path: &str) -> Result<Option<Value>> {
        let path = path_to_string(&parse_path(path)?);
        let cat = read(&self.catalog);
        let (Some(row), Some(col)) = (cat.row(entity), cat.field(&path)) else {
            return Ok(None);
        };
        let lane = self.lane_of(&cat, row, col);
        let snap = self.snapshot();
        let value = read(&self.lanes[lane]).get(row, col, snap.ts).cloned();
        Ok(value)
    }

    /// The id the catalog gave entity `name`: placements map ids to lanes.
    pub fn row_id(&self, name: &str) -> Option<RowId> {
        read(&self.catalog).row(name)
    }

    /// The id the catalog gave column `key`.
    pub fn column_id(&self, key: &Key) -> Option<ColumnId> {
        read(&self.catalog).col(key)
    }

    /// Every live cell as `(row, column, shape of the column)`, read row by
    /// row at one snapshot. Lets experiments place the same cells in other
    /// ways.
    pub fn cell_ids(&self) -> Vec<(RowId, ColumnId, Shape)> {
        let cat = read(&self.catalog);
        let snap = self.snapshot();
        let mut out = Vec::new();
        for row in 0..cat.rows_len() as RowId {
            for (col, _) in self.row_cells(row, snap.ts) {
                out.push((row, col, cat.shape(col)));
            }
        }
        out
    }

    /// `row(entity)`: everything about one entity, in every shape, read from
    /// the lanes its row spans at one snapshot.
    pub fn row(&self, entity: &str) -> Option<EntityView> {
        let cat = read(&self.catalog);
        let row = cat.row(entity)?;
        let cells = {
            let snap = self.snapshot();
            self.row_cells(row, snap.ts)
        };
        if cells.is_empty() {
            return None;
        }
        Some(assemble(&cat, row, cells))
    }

    /// [`Store::row`] as JSON text (the JSON of [`EntityView::to_json`]),
    /// written straight from the cells.
    pub fn row_json(&self, entity: &str) -> Option<String> {
        let cat = read(&self.catalog);
        let row = cat.row(entity)?;
        let cells = {
            let snap = self.snapshot();
            self.row_cells(row, snap.ts)
        };
        if cells.is_empty() {
            return None;
        }
        let mut out = String::with_capacity(64 + 32 * cells.len());
        write_entity(&cat, row, &cells, &mut out);
        Some(out)
    }

    /// One shape across all entities: every lane's executor scans its cells
    /// of that shape. With the shape rotation this is a diagonal of the
    /// matrix.
    pub fn shape(&self, shape: Shape) -> Vec<EntityView> {
        let wanted: Arc<Vec<bool>> = {
            let cat = read(&self.catalog);
            Arc::new(
                (0..cat.keys_len())
                    .map(|c| cat.shape(c as ColumnId) == shape)
                    .collect(),
            )
        };
        let snap = self.snapshot();
        let ts = snap.ts;
        let parts = self.exec.run(move |_, lane| {
            let views: Vec<(ColumnId, ColumnView)> = {
                let lane = read(lane);
                lane.columns()
                    .into_iter()
                    .filter(|&c| wanted.get(c as usize).copied().unwrap_or(false))
                    .map(|c| (c, lane.column_view(c, ts)))
                    .collect()
            };
            let mut out = Vec::new();
            for (col, view) in &views {
                view.for_each(|r, v| out.push((r, *col, v.clone())));
            }
            out
        });
        drop(snap);
        let mut by_row: BTreeMap<RowId, Vec<(ColumnId, Value)>> = BTreeMap::new();
        for (r, c, v) in parts.into_iter().flatten() {
            by_row.entry(r).or_default().push((c, v));
        }
        let cat = read(&self.catalog);
        by_row
            .into_iter()
            .map(|(r, mut cells)| {
                cells.sort_unstable_by_key(|&(c, _)| c);
                assemble(&cat, r, cells)
            })
            .collect()
    }

    /// The points of one series of an entity, in time order.
    pub fn history(&self, entity: &str, name: &str) -> Vec<(i64, Value)> {
        self.row(entity)
            .and_then(|v| v.history.get(name).cloned())
            .map(|points| points.into_iter().collect())
            .unwrap_or_default()
    }

    /// The `k` entities whose embedding `name` is most similar (cosine) to
    /// `query`, best first. A column read: every lane's executor scores its
    /// share.
    pub fn nearest(&self, name: &str, query: &[f32], k: usize) -> Vec<(String, f32)> {
        let Some(col) = read(&self.catalog).col(&Key::Vector(name.to_string())) else {
            return Vec::new();
        };
        let qn = query.iter().map(|x| x * x).sum::<f32>().sqrt();
        if qn == 0.0 || k == 0 {
            return Vec::new();
        }
        let query: Arc<[f32]> = query.into();
        let snap = self.snapshot();
        let parts = self.on_column(col, snap.ts, move |view| {
            let mut scored = Vec::new();
            view.for_each(|r, v| {
                if let Some(x) = v.as_vector() {
                    if x.len() == query.len() {
                        let dot: f32 = x.iter().zip(query.iter()).map(|(a, b)| a * b).sum();
                        let xn = x.iter().map(|a| a * a).sum::<f32>().sqrt();
                        if xn > 0.0 {
                            scored.push((dot / (qn * xn), r));
                        }
                    }
                }
            });
            best(scored, k)
        });
        drop(snap);
        let cat = read(&self.catalog);
        best(parts.into_iter().flatten().collect(), k)
            .into_iter()
            .map(|(score, r)| (cat.name(r).to_string(), score))
            .collect()
    }

    /// The document (or single value) stored at `path` of an entity.
    pub fn document(&self, entity: &str, path: &str) -> Result<Option<Json>> {
        let segs = parse_path(path)?;
        let root = path_to_string(&segs);
        let cat = read(&self.catalog);
        let Some(row) = cat.row(entity) else {
            return Ok(None);
        };
        let cells = {
            let snap = self.snapshot();
            self.row_cells(row, snap.ts)
        };
        let mut leaves: Vec<(&str, Value)> = cells
            .into_iter()
            .filter_map(|(c, v)| match cat.key(c) {
                Key::Field(p) if is_within(p, &root) => Some((p.as_str(), v)),
                _ => None,
            })
            .collect();
        if leaves.is_empty() {
            return Ok(None);
        }
        leaves.sort_by(|a, b| a.0.cmp(b.0));
        Ok(Some(unflatten(leaves.into_iter().map(|(p, v)| {
            let full = parse_path(p).expect("stored paths are valid");
            (full[segs.len()..].to_vec(), v)
        }))))
    }

    /// The live cells of a column at one snapshot, by row, read by every
    /// lane's executor.
    fn column_cells(&self, col: ColumnId) -> Vec<(RowId, Value)> {
        let snap = self.snapshot();
        let parts = self.on_column(col, snap.ts, |view| {
            let mut out = Vec::new();
            view.for_each(|r, v| out.push((r, v.clone())));
            out
        });
        drop(snap);
        let mut cells: Vec<(RowId, Value)> = parts.into_iter().flatten().collect();
        cells.sort_unstable_by_key(|&(r, _)| r);
        cells
    }

    /// `column(path)`: one field across every entity that has it,
    /// `(entity, value)` in order of entity creation.
    pub fn column(&self, path: &str) -> Result<Vec<(String, Value)>> {
        let path = path_to_string(&parse_path(path)?);
        let Some(col) = read(&self.catalog).field(&path) else {
            return Ok(Vec::new());
        };
        Ok(self.named_column(col))
    }

    /// One key of any kind across every entity: a field, an edge, an
    /// embedding or one time bucket of a series.
    pub fn column_of(&self, key: &Key) -> Vec<(String, Value)> {
        let col = read(&self.catalog).col(key);
        col.map(|col| self.named_column(col)).unwrap_or_default()
    }

    fn named_column(&self, col: ColumnId) -> Vec<(String, Value)> {
        let cells = self.column_cells(col);
        let cat = read(&self.catalog);
        cells
            .into_iter()
            .map(|(r, v)| (cat.name(r).to_string(), v))
            .collect()
    }

    /// Entities with an edge `label` pointing to `target` (a column read).
    pub fn in_edges(&self, target: &str, label: &str) -> Vec<String> {
        let col = {
            let cat = read(&self.catalog);
            cat.row(target).and_then(|t| {
                cat.col(&Key::Edge {
                    label: label.to_string(),
                    target: t,
                })
            })
        };
        let Some(col) = col else {
            return Vec::new();
        };
        let cells = self.column_cells(col);
        let cat = read(&self.catalog);
        cells
            .into_iter()
            .map(|(r, _)| cat.name(r).to_string())
            .collect()
    }

    /// Edges leaving `source` (a row read): `(label, target, value)`.
    pub fn out_edges(&self, source: &str, label: Option<&str>) -> Vec<(String, String, Value)> {
        let cat = read(&self.catalog);
        let Some(row) = cat.row(source) else {
            return Vec::new();
        };
        let cells = {
            let snap = self.snapshot();
            self.row_cells(row, snap.ts)
        };
        let mut out: Vec<(String, String, Value)> = cells
            .into_iter()
            .filter_map(|(c, v)| match cat.key(c) {
                Key::Edge { label: l, target } if label.is_none_or(|x| x == l) => {
                    Some((l.clone(), cat.name(*target).to_string(), v))
                }
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// Count, sum, minimum and maximum of a numeric field over all
    /// entities at one snapshot, every lane scanned by its executor.
    pub fn aggregate(&self, path: &str) -> Result<Aggregate> {
        let path = path_to_string(&parse_path(path)?);
        let col = read(&self.catalog).field(&path);
        Ok(col.map(|col| self.aggregate_col(col)).unwrap_or_default())
    }

    /// [`Store::aggregate`] over a key of any kind, for example one time
    /// bucket of a series.
    pub fn aggregate_of(&self, key: &Key) -> Aggregate {
        let col = read(&self.catalog).col(key);
        col.map(|col| self.aggregate_col(col)).unwrap_or_default()
    }

    fn aggregate_col(&self, col: ColumnId) -> Aggregate {
        let snap = self.snapshot();
        self.on_column(col, snap.ts, |view| {
            let mut a = Aggregate::default();
            view.for_each(|_, v| {
                if let Some(x) = v.as_f64() {
                    a.add(x);
                }
            });
            a
        })
        .into_iter()
        .fold(Aggregate::default(), Aggregate::merge)
    }

    pub fn stats(&self) -> Stats {
        let (entities, keys) = {
            let cat = read(&self.catalog);
            (cat.rows_len(), cat.keys_len())
        };
        Stats {
            entities,
            keys,
            wal_bytes: self.wal.len(),
            lanes: self
                .lanes
                .iter()
                .map(|l| {
                    let l = read(l);
                    LaneStats {
                        memtable_cells: l.mem_cells() + l.frozen_cells(),
                        memtable_versions: l.mem_versions(),
                        sealed_cells: l.tile_cells(),
                        tiles: l.tiles.len(),
                    }
                })
                .collect(),
        }
    }
}

impl Drop for Store {
    /// Writes out a buffered log, so a clean shutdown loses nothing.
    fn drop(&mut self) {
        if self.check().is_ok() {
            let _ = self.wal.flush();
        }
    }
}
