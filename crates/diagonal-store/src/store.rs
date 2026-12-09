//! The store: the Entity Matrix of one machine, split into diagonal lanes.
//!
//! ```text
//! commit(tx) ──► WAL (one record) ──► memtables of the lanes
//!                                        │ seal (threshold reached)
//!                                        ▼
//!                       one tile per lane + catalog + MANIFEST ──► WAL emptied
//! ```
//!
//! The MANIFEST is the commit point of a seal or compaction: it lists the
//! layout, the catalog file and the tiles of every lane. Files it does not
//! list are leftovers of an interrupted seal and are removed on open. The WAL
//! is replayed over the tiles on open; replaying a record that a seal already
//! covered is harmless, because every cell write is idempotent.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;

use crate::catalog::{Catalog, ColumnId, Key, RowId, Shape};
use crate::codec::{check_crc, corrupt, put_str, put_varint, seal_crc, Reader};
use crate::error::{Error, Result};
use crate::json::{flatten, is_within, parse_path, path_to_string, unflatten, Json, Seg};
use crate::lane::Lane;
use crate::tile::Tile;
use crate::value::{decode_cell, encode_cell, Value};
use crate::wal::Wal;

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
    pub seal_threshold: usize,
    /// Compact a lane once it has more than this many tiles.
    pub max_tiles: usize,
    /// `fsync` the log on every commit.
    pub sync: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            lanes: 8,
            placement: Placement::Diagonal,
            seal_threshold: 1 << 20,
            max_tiles: 8,
            sync: true,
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

#[derive(Clone, Debug)]
pub struct LaneStats {
    pub memtable_cells: usize,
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
}

pub struct Store {
    dir: PathBuf,
    opts: Options,
    lanes_n: usize,
    placement: Placement,
    catalog: Catalog,
    lanes: Vec<Lane>,
    wal: Wal,
    next_seq: u64,
    catalog_seq: u64,
    poisoned: bool,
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
        let catalog = if manifest.catalog_seq == 0 {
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
                lane.tiles.push(tile);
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
        let (wal, records) = Wal::open(&dir.join("wal.log"), opts.sync)?;
        let mut store = Store {
            dir,
            opts,
            lanes_n: manifest.lanes,
            placement: manifest.placement,
            catalog,
            lanes,
            wal,
            next_seq: manifest.next_seq,
            catalog_seq: manifest.catalog_seq,
            poisoned: false,
        };
        for record in &records {
            store.replay(record)?;
        }
        Ok(store)
    }

    pub fn lanes(&self) -> usize {
        self.lanes_n
    }

    pub fn placement(&self) -> Placement {
        self.placement
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn lane_of(&self, row: RowId, col: ColumnId) -> usize {
        self.placement
            .lane(self.lanes_n, row, col, self.catalog.shape(col))
    }

    fn replay(&mut self, data: &[u8]) -> Result<()> {
        let mut r = Reader::new(data);
        for _ in 0..r.usize()? {
            let id = r.u32()?;
            let name = r.str()?;
            self.catalog.restore_row(id, &name)?;
        }
        for _ in 0..r.usize()? {
            let id = r.u32()?;
            let key = Key::decode(&mut r)?;
            self.catalog.restore_key(id, key)?;
        }
        for _ in 0..r.usize()? {
            let row = r.u32()?;
            let col = r.u32()?;
            let cell = decode_cell(&mut r)?;
            if row as usize >= self.catalog.rows_len() || col as usize >= self.catalog.keys_len() {
                return Err(corrupt("log refers to an unknown entity or key"));
            }
            let lane = self.lane_of(row, col);
            self.lanes[lane].put(row, col, cell);
        }
        if !r.is_empty() {
            return Err(corrupt("trailing bytes in log record"));
        }
        Ok(())
    }

    fn intern_row(&mut self, name: &str, b: &mut Batch) -> RowId {
        if let Some(id) = self.catalog.row(name) {
            return id;
        }
        let id = self.catalog.add_row(name);
        b.rows.push((id, name.to_string()));
        id
    }

    fn intern_key(&mut self, key: Key, b: &mut Batch) -> ColumnId {
        if let Some(id) = self.catalog.col(&key) {
            return id;
        }
        let id = self.catalog.add_key(key.clone());
        b.keys.push((id, key));
        id
    }

    /// Deletes, within the batch, the fields of `row` at `segs`, inside it,
    /// and at its ancestors (a scalar cannot also have children).
    fn clear(
        &self,
        row: RowId,
        segs: &[Seg],
        first_new_row: RowId,
        existing: &mut HashMap<RowId, Vec<ColumnId>>,
        b: &mut Batch,
    ) {
        let root = path_to_string(segs);
        let ancestors: Vec<String> = (1..segs.len())
            .map(|i| path_to_string(&segs[..i]))
            .collect();
        let hit = |col: ColumnId| match self.catalog.key(col) {
            Key::Field(p) => is_within(p, &root) || ancestors.contains(p),
            Key::Edge { .. } | Key::Vector(_) | Key::Series { .. } => false,
        };
        let mut doomed: Vec<ColumnId> = Vec::new();
        if row < first_new_row {
            let cols = existing
                .entry(row)
                .or_insert_with(|| self.row_cells(row).into_iter().map(|(c, _)| c).collect());
            doomed.extend(cols.iter().copied().filter(|&c| hit(c)));
        }
        doomed.extend(
            b.cells
                .range((row, 0)..=(row, ColumnId::MAX))
                .filter(|(_, v)| v.is_some())
                .map(|(&(_, c), _)| c)
                .filter(|&c| hit(c)),
        );
        for c in doomed {
            b.cells.insert((row, c), None);
        }
    }

    /// Commits a transaction: one log record, then the memtables. Seals when
    /// the memtables reach the threshold.
    pub fn commit(&mut self, tx: Tx) -> Result<()> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        // Validate first, so a bad path changes nothing.
        for op in &tx.ops {
            match op {
                Op::Set { path, .. } | Op::Doc { path, .. } | Op::Remove { path, .. } => {
                    parse_path(path)?;
                }
                Op::Link { .. } | Op::Unlink { .. } | Op::Vector { .. } | Op::Record { .. } => {}
            }
        }
        let first_new_row = RowId::try_from(self.catalog.rows_len()).expect("row ids fit u32");
        let mut b = Batch::default();
        let mut existing = HashMap::new();
        for op in tx.ops {
            match op {
                Op::Set {
                    entity,
                    path,
                    value,
                } => {
                    let segs = parse_path(&path)?;
                    let row = self.intern_row(&entity, &mut b);
                    self.clear(row, &segs, first_new_row, &mut existing, &mut b);
                    let col = self.intern_key(Key::Field(path_to_string(&segs)), &mut b);
                    b.cells.insert((row, col), Some(value));
                }
                Op::Doc { entity, path, doc } => {
                    let segs = parse_path(&path)?;
                    let row = self.intern_row(&entity, &mut b);
                    self.clear(row, &segs, first_new_row, &mut existing, &mut b);
                    let mut leaves = Vec::new();
                    flatten(&path_to_string(&segs), &doc, &mut leaves);
                    for (p, v) in leaves {
                        let col = self.intern_key(Key::Field(p), &mut b);
                        b.cells.insert((row, col), Some(v));
                    }
                }
                Op::Remove { entity, path } => {
                    let segs = parse_path(&path)?;
                    if let Some(row) = self.catalog.row(&entity) {
                        self.clear(row, &segs, first_new_row, &mut existing, &mut b);
                    }
                }
                Op::Link {
                    source,
                    label,
                    target,
                    value,
                } => {
                    let s = self.intern_row(&source, &mut b);
                    let t = self.intern_row(&target, &mut b);
                    let col = self.intern_key(Key::Edge { label, target: t }, &mut b);
                    b.cells.insert((s, col), Some(value));
                }
                Op::Unlink {
                    source,
                    label,
                    target,
                } => {
                    if let (Some(s), Some(t)) =
                        (self.catalog.row(&source), self.catalog.row(&target))
                    {
                        if let Some(col) = self.catalog.col(&Key::Edge { label, target: t }) {
                            b.cells.insert((s, col), None);
                        }
                    }
                }
                Op::Vector {
                    entity,
                    name,
                    values,
                } => {
                    let row = self.intern_row(&entity, &mut b);
                    let col = self.intern_key(Key::Vector(name), &mut b);
                    b.cells.insert((row, col), Some(Value::Vector(values)));
                }
                Op::Record {
                    entity,
                    name,
                    bucket,
                    value,
                } => {
                    let row = self.intern_row(&entity, &mut b);
                    let col = self.intern_key(Key::Series { name, bucket }, &mut b);
                    b.cells.insert((row, col), Some(value));
                }
            }
        }
        if b.rows.is_empty() && b.keys.is_empty() && b.cells.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.wal.append(&b.encode()) {
            self.poisoned = true;
            return Err(e);
        }
        for ((row, col), cell) in b.cells {
            let lane = self.lane_of(row, col);
            self.lanes[lane].put(row, col, cell);
        }
        if self.lanes.iter().map(Lane::mem_cells).sum::<usize>() >= self.opts.seal_threshold {
            self.seal()?;
        }
        Ok(())
    }

    /// Writes every lane's memtable as a new tile, in parallel, then empties
    /// the log.
    pub fn seal(&mut self) -> Result<()> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        if self.lanes.iter().all(|l| l.mem_cells() == 0) {
            return Ok(());
        }
        let seq = self.next_seq;
        let dir = &self.dir;
        let built: Vec<Result<Option<Tile>>> = thread::scope(|s| {
            let handles: Vec<_> = self
                .lanes
                .iter()
                .enumerate()
                .map(|(i, lane)| {
                    s.spawn(move || -> Result<Option<Tile>> {
                        if lane.mem_cells() == 0 {
                            return Ok(None);
                        }
                        let tile = lane.mem_tile(seq);
                        write_synced(&tile_path(dir, i, seq), &tile.encode())?;
                        Ok(Some(tile))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("seal thread panicked"))
                .collect()
        });
        // On error the new files are not in the manifest; the next open removes them.
        let tiles = built.into_iter().collect::<Result<Vec<_>>>()?;
        write_synced(
            &self.dir.join(catalog_file(seq)),
            &seal_crc(self.catalog.encode()),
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
                    l.tiles
                        .iter()
                        .map(|x| x.seq)
                        .chain(t.as_ref().map(|t| t.seq))
                        .collect()
                })
                .collect(),
        }
        .write(&self.dir)?;
        // The manifest is the commit point: from here on the seal has happened.
        for (lane, tile) in self.lanes.iter_mut().zip(tiles) {
            if let Some(t) = tile {
                lane.tiles.push(t);
            }
            lane.clear_mem();
        }
        let old_catalog = self.catalog_seq;
        self.catalog_seq = seq;
        self.next_seq = seq + 1;
        if old_catalog != 0 {
            let _ = fs::remove_file(self.dir.join(catalog_file(old_catalog)));
        }
        if let Err(e) = self.wal.reset() {
            self.poisoned = true;
            return Err(e);
        }
        if self
            .lanes
            .iter()
            .any(|l| l.tiles.len() > self.opts.max_tiles)
        {
            self.compact()?;
        }
        Ok(())
    }

    /// Merges the tiles of every lane that has more than one into a single
    /// tile, dropping deleted and overwritten cells.
    pub fn compact(&mut self) -> Result<()> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        let seq = self.next_seq;
        let dir = &self.dir;
        let built: Vec<Result<Option<Tile>>> = thread::scope(|s| {
            let handles: Vec<_> = self
                .lanes
                .iter()
                .enumerate()
                .map(|(i, lane)| {
                    s.spawn(move || -> Result<Option<Tile>> {
                        if lane.tiles.len() < 2 {
                            return Ok(None);
                        }
                        let tile = lane.compacted_tile(seq);
                        write_synced(&tile_path(dir, i, seq), &tile.encode())?;
                        Ok(Some(tile))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("compaction thread panicked"))
                .collect()
        });
        let tiles = built.into_iter().collect::<Result<Vec<_>>>()?;
        if tiles.iter().all(Option::is_none) {
            return Ok(());
        }
        Manifest {
            lanes: self.lanes_n,
            placement: self.placement,
            catalog_seq: self.catalog_seq,
            next_seq: seq + 1,
            tiles: self
                .lanes
                .iter()
                .zip(&tiles)
                .map(|(l, t)| match t {
                    Some(t) => vec![t.seq],
                    None => l.tiles.iter().map(|x| x.seq).collect(),
                })
                .collect(),
        }
        .write(&self.dir)?;
        for (i, (lane, tile)) in self.lanes.iter_mut().zip(tiles).enumerate() {
            if let Some(t) = tile {
                for old in std::mem::replace(&mut lane.tiles, vec![t]) {
                    let _ = fs::remove_file(tile_path(&self.dir, i, old.seq));
                }
            }
        }
        self.next_seq = seq + 1;
        Ok(())
    }

    fn row_cells(&self, row: RowId) -> Vec<(ColumnId, Value)> {
        let mut out = Vec::new();
        for lane in self.placement.row_lanes(self.lanes_n, row) {
            self.lanes[lane].row(row, &mut out);
        }
        out
    }

    fn field_col(&self, path: &str) -> Result<Option<ColumnId>> {
        let segs = parse_path(path)?;
        Ok(self.catalog.col(&Key::Field(path_to_string(&segs))))
    }

    /// The value at one field path of one entity.
    pub fn get(&self, entity: &str, path: &str) -> Result<Option<Value>> {
        let col = self.field_col(path)?;
        let (Some(row), Some(col)) = (self.catalog.row(entity), col) else {
            return Ok(None);
        };
        Ok(self.lanes[self.lane_of(row, col)].get(row, col).cloned())
    }

    /// Builds the view of one entity from its cells.
    fn assemble(&self, row: RowId, cells: Vec<(ColumnId, Value)>) -> EntityView {
        let mut leaves: Vec<(&str, Value)> = Vec::new();
        let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut vectors = BTreeMap::new();
        let mut history: BTreeMap<String, BTreeMap<i64, Value>> = BTreeMap::new();
        for (c, v) in cells {
            match self.catalog.key(c) {
                Key::Field(p) => leaves.push((p, v)),
                Key::Edge { label, target } => edges
                    .entry(label.clone())
                    .or_default()
                    .push(self.catalog.name(*target).to_string()),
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
            name: self.catalog.name(row).to_string(),
            fields,
            edges,
            vectors,
            history,
        }
    }

    /// `row(entity)`: everything about one entity, in every shape, read from
    /// the lanes its row spans.
    pub fn row(&self, entity: &str) -> Option<EntityView> {
        let row = self.catalog.row(entity)?;
        let cells = self.row_cells(row);
        if cells.is_empty() {
            return None;
        }
        Some(self.assemble(row, cells))
    }

    /// One shape across all entities: every lane scans its cells of that
    /// shape in parallel. With the shape rotation this is a diagonal of the
    /// matrix.
    pub fn shape(&self, shape: Shape) -> Vec<EntityView> {
        let catalog = &self.catalog;
        let parts: Vec<Vec<(RowId, ColumnId, Value)>> = thread::scope(|s| {
            let handles: Vec<_> = self
                .lanes
                .iter()
                .map(|lane| {
                    s.spawn(move || {
                        let mut out = Vec::new();
                        for col in lane.columns() {
                            if catalog.shape(col) == shape {
                                lane.column(col, |r, v| out.push((r, col, v.clone())));
                            }
                        }
                        out
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("scan thread panicked"))
                .collect()
        });
        let mut by_row: BTreeMap<RowId, Vec<(ColumnId, Value)>> = BTreeMap::new();
        for (r, c, v) in parts.into_iter().flatten() {
            by_row.entry(r).or_default().push((c, v));
        }
        by_row
            .into_iter()
            .map(|(r, mut cells)| {
                cells.sort_unstable_by_key(|&(c, _)| c);
                self.assemble(r, cells)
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
    /// `query`, best first. A column read: every lane scores its share in
    /// parallel.
    pub fn nearest(&self, name: &str, query: &[f32], k: usize) -> Vec<(String, f32)> {
        let Some(col) = self.catalog.col(&Key::Vector(name.to_string())) else {
            return Vec::new();
        };
        let qn = query.iter().map(|x| x * x).sum::<f32>().sqrt();
        if qn == 0.0 || k == 0 {
            return Vec::new();
        }
        let best = |mut v: Vec<(f32, RowId)>| {
            v.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            v.truncate(k);
            v
        };
        let parts: Vec<Vec<(f32, RowId)>> = thread::scope(|s| {
            let handles: Vec<_> = self
                .lanes
                .iter()
                .map(|lane| {
                    s.spawn(move || {
                        let mut scored = Vec::new();
                        lane.column(col, |r, v| {
                            if let Some(x) = v.as_vector() {
                                if x.len() == query.len() {
                                    let dot: f32 = x.iter().zip(query).map(|(a, b)| a * b).sum();
                                    let xn = x.iter().map(|a| a * a).sum::<f32>().sqrt();
                                    if xn > 0.0 {
                                        scored.push((dot / (qn * xn), r));
                                    }
                                }
                            }
                        });
                        best(scored)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("scan thread panicked"))
                .collect()
        });
        best(parts.into_iter().flatten().collect())
            .into_iter()
            .map(|(score, r)| (self.catalog.name(r).to_string(), score))
            .collect()
    }

    /// The document (or single value) stored at `path` of an entity.
    pub fn document(&self, entity: &str, path: &str) -> Result<Option<Json>> {
        let segs = parse_path(path)?;
        let root = path_to_string(&segs);
        let Some(row) = self.catalog.row(entity) else {
            return Ok(None);
        };
        let mut leaves: Vec<(&str, Value)> = self
            .row_cells(row)
            .into_iter()
            .filter_map(|(c, v)| match self.catalog.key(c) {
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

    fn column_cells(&self, col: ColumnId) -> Vec<(RowId, Value)> {
        let mut cells = Vec::new();
        for lane in &self.lanes {
            lane.column(col, |r, v| cells.push((r, v.clone())));
        }
        cells.sort_unstable_by_key(|&(r, _)| r);
        cells
    }

    /// `column(path)`: one field across every entity that has it,
    /// `(entity, value)` in order of entity creation.
    pub fn column(&self, path: &str) -> Result<Vec<(String, Value)>> {
        let Some(col) = self.field_col(path)? else {
            return Ok(Vec::new());
        };
        Ok(self.named_column(col))
    }

    /// One key of any kind across every entity: a field, an edge, an
    /// embedding or one time bucket of a series.
    pub fn column_of(&self, key: &Key) -> Vec<(String, Value)> {
        self.catalog
            .col(key)
            .map(|col| self.named_column(col))
            .unwrap_or_default()
    }

    fn named_column(&self, col: ColumnId) -> Vec<(String, Value)> {
        self.column_cells(col)
            .into_iter()
            .map(|(r, v)| (self.catalog.name(r).to_string(), v))
            .collect()
    }

    /// Entities with an edge `label` pointing to `target` (a column read).
    pub fn in_edges(&self, target: &str, label: &str) -> Vec<String> {
        let Some(t) = self.catalog.row(target) else {
            return Vec::new();
        };
        let Some(col) = self.catalog.col(&Key::Edge {
            label: label.to_string(),
            target: t,
        }) else {
            return Vec::new();
        };
        self.column_cells(col)
            .into_iter()
            .map(|(r, _)| self.catalog.name(r).to_string())
            .collect()
    }

    /// Edges leaving `source` (a row read): `(label, target, value)`.
    pub fn out_edges(&self, source: &str, label: Option<&str>) -> Vec<(String, String, Value)> {
        let Some(row) = self.catalog.row(source) else {
            return Vec::new();
        };
        let mut out: Vec<(String, String, Value)> = self
            .row_cells(row)
            .into_iter()
            .filter_map(|(c, v)| match self.catalog.key(c) {
                Key::Edge { label: l, target } if label.is_none_or(|x| x == l) => {
                    Some((l.clone(), self.catalog.name(*target).to_string(), v))
                }
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// Count, sum, minimum and maximum of a numeric field over all
    /// entities, every lane scanned by its own thread.
    pub fn aggregate(&self, path: &str) -> Result<Aggregate> {
        Ok(self
            .field_col(path)?
            .map(|col| self.aggregate_col(col))
            .unwrap_or_default())
    }

    /// [`Store::aggregate`] over a key of any kind, for example one time
    /// bucket of a series.
    pub fn aggregate_of(&self, key: &Key) -> Aggregate {
        self.catalog
            .col(key)
            .map(|col| self.aggregate_col(col))
            .unwrap_or_default()
    }

    fn aggregate_col(&self, col: ColumnId) -> Aggregate {
        let parts: Vec<Aggregate> = thread::scope(|s| {
            let handles: Vec<_> = self
                .lanes
                .iter()
                .map(|lane| {
                    s.spawn(move || {
                        let mut a = Aggregate::default();
                        lane.column(col, |_, v| {
                            if let Some(x) = v.as_f64() {
                                a.add(x);
                            }
                        });
                        a
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("scan thread panicked"))
                .collect()
        });
        parts
            .into_iter()
            .fold(Aggregate::default(), Aggregate::merge)
    }

    pub fn stats(&self) -> Stats {
        Stats {
            entities: self.catalog.rows_len(),
            keys: self.catalog.keys_len(),
            wal_bytes: self.wal.len(),
            lanes: self
                .lanes
                .iter()
                .map(|l| LaneStats {
                    memtable_cells: l.mem_cells(),
                    sealed_cells: l.tile_cells(),
                    tiles: l.tiles.len(),
                })
                .collect(),
        }
    }
}
