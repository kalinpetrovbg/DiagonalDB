//! The store: a sparse matrix on one machine, split into diagonal lanes.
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
//! - Each point, row, column, mirror or diagonal read observes one snapshot
//!   across all lanes, including changes to the disagreement index.
//! - **Snapshot reads**: a read holds a lane only while it
//!   copies that lane's recent cells (a row, or a column's memtable part);
//!   it scans the tiles, which never change, without holding anything.
//! - When `commit` returns, every later read sees the transaction.
//!
//! **Writers.** A paired commit locks both directions and both endpoint
//! counters. Disjoint lane sets can proceed independently. Writes to the
//! same cell get timestamps in the order they are logged.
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

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError,
};
use std::time::Duration;

use crate::catalog::{Catalog, ColumnId, RowId, INDEX};
use crate::codec::{check_crc, corrupt, put_str, put_varint, seal_crc, Reader};
use crate::error::{Error, Result};
use crate::executor::Executors;
use crate::lane::{merge_tiles, ColumnView, Lane, Ts};
use crate::snapshot::{Clock, Readers, Snapshot};
use crate::tile::Tile;
use crate::timing::{Probe, Stage};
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
    /// Symmetric hash of the unordered pair, for comparison with the diagonal.
    PairHash,
}

impl Placement {
    pub fn lane(self, lanes: usize, row: RowId, col: ColumnId) -> usize {
        let (r, c) = (row as usize, col as usize);
        match self {
            Placement::Diagonal => (r + c) % lanes,
            Placement::Banded(k) => (r + (c % k) * (lanes / k)) % lanes,
            Placement::ByRow => r % lanes,
            Placement::PairHash => {
                let key = (u64::from(row.min(col)) << 32) | u64::from(row.max(col));
                let mut z = key.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                ((z ^ (z >> 31)) % lanes as u64) as usize
            }
        }
    }

    /// The lanes that may hold cells of this row.
    pub fn row_lanes(self, lanes: usize, row: RowId) -> Vec<usize> {
        let r = row as usize;
        match self {
            Placement::Diagonal | Placement::PairHash => (0..lanes).collect(),
            Placement::Banded(k) => (0..k).map(|j| (r + j * (lanes / k)) % lanes).collect(),
            Placement::ByRow => vec![r % lanes],
        }
    }

    fn validate(self, lanes: usize) -> Result<()> {
        if lanes == 0 || lanes > 4096 {
            return Err(Error::Options("lanes must be between 1 and 4096".into()));
        }
        if let Placement::Banded(k) = self {
            if k == 0 || !lanes.is_multiple_of(k) {
                return Err(Error::Options(
                    "band width must divide the lane count".into(),
                ));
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
            Placement::PairHash => buf.push(4),
        }
    }

    fn decode(r: &mut Reader) -> Result<Placement> {
        match r.u8()? {
            0 => Ok(Placement::Diagonal),
            1 => Ok(Placement::ByRow),
            2 => Ok(Placement::Banded(r.usize()?)),
            4 => Ok(Placement::PairHash),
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
            Placement::PairHash => f.write_str("pair hash"),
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

struct Op {
    row: String,
    col: String,
    value: Option<Value>,
}

/// A group of writes that commit together, atomically.
#[derive(Default)]
pub struct Tx {
    ops: Vec<Op>,
}

impl Tx {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes a single cell. Names are literal, including dots and brackets.
    pub fn set(&mut self, row: &str, col: &str, value: impl Into<Value>) -> &mut Self {
        self.ops.push(Op {
            row: row.into(),
            col: col.into(),
            value: Some(value.into()),
        });
        self
    }

    pub fn remove(&mut self, row: &str, col: &str) -> &mut Self {
        self.ops.push(Op {
            row: row.into(),
            col: col.into(),
            value: None,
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

/// All the cells in a row at one snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityView {
    pub name: String,
    pub fields: BTreeMap<String, Value>,
}

/// The two independent statements about a pair. None means no statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Mirror {
    pub forward: Option<Value>,
    pub reverse: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    pub peer: String,
    pub values: Mirror,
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
    /// Physical cells including index entries, tombstones and copies in
    /// different tiles that compaction has yet to merge.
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
    paired: bool,
    lanes: usize,
    placement: Placement,
    catalog_seq: u64,
    next_seq: u64,
    tiles: Vec<Vec<u64>>,
}

impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut buf = b"DGM2".to_vec();
        buf.push(u8::from(self.paired));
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
        let magic = r.bytes(4)?;
        if magic == b"DGM1" {
            return Err(Error::Options("older database format (DGM1); open with the previous release or use a new directory".into()));
        }
        if magic != b"DGM2" {
            return Err(corrupt("not a manifest"));
        }
        let paired = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(corrupt("invalid axis mode")),
        };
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
            paired,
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
    keys: Vec<(ColumnId, String)>,
    cells: BTreeMap<(RowId, ColumnId), Option<Value>>,
}

impl Batch {
    /// Compare each unordered pair once. Only a change in agreement needs
    /// new index entries. Add net deltas to each endpoint just once, using
    /// the same WAL record and commit timestamp as the base cells.
    fn reconcile<'a>(
        &mut self,
        current: impl Fn(RowId, ColumnId) -> Option<&'a Value>,
    ) -> Result<()> {
        // Every newly interned name has a visible zero, even if its first
        // statement was removed in the same transaction.
        let mut delta: BTreeMap<RowId, i64> = self.rows.iter().map(|(id, _)| (*id, 0)).collect();
        let mut index = Vec::new();
        for (&(a, b), value) in &self.cells {
            let other = self.cells.get(&(b, a));
            if a > b && other.is_some() {
                continue;
            }
            let old_a = current(a, b);
            let old_b = current(b, a);
            let was = old_a != old_b;
            let now = value.as_ref() != other.map_or(old_b, Option::as_ref);
            if was == now {
                continue;
            }
            let change = if now { 1 } else { -1 };
            for (owner, peer) in [(a, b), (b, a)] {
                *delta.entry(owner).or_default() += change;
                index.push(((peer, INDEX | owner), now.then_some(Value::Bool(true))));
            }
        }
        for (id, change) in delta {
            let count = match current(id, id) {
                Some(Value::Int(_)) if change == 0 => continue,
                Some(Value::Int(n)) => n.checked_add(change).filter(|n| *n >= 0),
                None if change >= 0 => Some(change),
                _ => None,
            }
            .ok_or_else(|| corrupt("invalid disagreement count"))?;
            self.cells.insert((id, id), Some(Value::Int(count)));
        }
        self.cells.extend(index);
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        // Avoid growing the payload several times under the lane guards.
        // A report, its two markers and two small counts usually fit here.
        let mut buf = Vec::with_capacity(64);
        put_varint(&mut buf, self.rows.len() as u64);
        for (id, name) in &self.rows {
            put_varint(&mut buf, u64::from(*id));
            put_str(&mut buf, name);
        }
        put_varint(&mut buf, self.keys.len() as u64);
        for (id, key) in &self.keys {
            put_varint(&mut buf, u64::from(*id));
            put_str(&mut buf, key);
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

/// Try the entire sorted set. Never keep a prefix while backing off.
/// No cell is read or changed until all guards have been acquired.
fn try_lanes<'a>(
    lanes: &'a [RwLock<Lane>],
    ids: &[usize],
    guards: &mut Vec<RwLockWriteGuard<'a, Lane>>,
) -> bool {
    debug_assert!(guards.is_empty());
    for &id in ids {
        match lanes[id].try_write() {
            Ok(guard) => guards.push(guard),
            Err(TryLockError::Poisoned(err)) => guards.push(err.into_inner()),
            Err(TryLockError::WouldBlock) => {
                guards.clear();
                return false;
            }
        }
    }
    true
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
        if let Some(id) = self.get().rows.id(name) {
            return Some(id);
        }
        match self {
            Cat::Shared(_) => None,
            Cat::Exclusive(c) => {
                let id = c.rows.add(name);
                b.rows.push((id, name.to_string()));
                Some(id)
            }
        }
    }

    fn col(&mut self, name: &str, b: &mut Batch) -> Option<ColumnId> {
        if self.get().columns.is_none() {
            return self.row(name, b);
        }
        if let Some(id) = self.get().cols().id(name) {
            return Some(id);
        }
        match self {
            Cat::Shared(_) => None,
            Cat::Exclusive(cat) => {
                let id = cat.columns.as_mut()?.add(name);
                b.keys.push((id, name.to_owned()));
                Some(id)
            }
        }
    }
}

/// Collapse repeated writes to the final value before comparing both sides.
fn plan(mut cat: Cat<'_>, ops: &[Op]) -> Option<Batch> {
    let mut b = Batch::default();
    for op in ops {
        let (row, col) = if op.value.is_some() {
            (cat.row(&op.row, &mut b)?, cat.col(&op.col, &mut b)?)
        } else {
            let Some(row) = cat.get().rows.id(&op.row) else {
                continue;
            };
            let Some(col) = cat.get().cols().id(&op.col) else {
                continue;
            };
            (row, col)
        };
        b.cells.insert((row, col), op.value.clone());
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
        catalog.rows.restore(id, &name)?;
    }
    for _ in 0..r.usize()? {
        let id = r.u32()?;
        let key = r.str()?;
        catalog
            .columns
            .as_mut()
            .ok_or_else(|| corrupt("unexpected second axis"))?
            .restore(id, &key)?;
    }
    for _ in 0..r.usize()? {
        let row = r.u32()?;
        let col = r.u32()?;
        let cell = decode_cell(&mut r)?;
        if row as usize >= catalog.rows.len()
            || (col & !INDEX) as usize >= catalog.cols().len()
            || (col & INDEX != 0 && catalog.columns.is_some())
        {
            return Err(corrupt("log refers to an unknown entity or key"));
        }
        let lane = placement.lane(lanes.len(), row, col & !INDEX);
        lanes[lane].put(row, col, 0, cell, 0);
    }
    if !r.is_empty() {
        return Err(corrupt("trailing bytes in log record"));
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Store {
    paired: bool,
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
    /// Open a matrix with independent row and column names.
    pub fn open(dir: impl AsRef<Path>, opts: Options) -> Result<Store> {
        Self::open_matrix(dir.as_ref(), opts, false)
    }

    /// Open a matrix with one common axis. The main diagonal is read-only
    /// and holds the number of differing or one-sided pairs per name.
    pub fn open_paired(dir: impl AsRef<Path>, opts: Options) -> Result<Store> {
        Self::open_matrix(dir.as_ref(), opts, true)
    }

    pub fn is_paired(&self) -> bool {
        self.paired
    }

    fn open_matrix(dir: &Path, opts: Options, paired: bool) -> Result<Store> {
        let dir = dir.to_path_buf();
        fs::create_dir_all(&dir)?;
        let manifest = match Manifest::read(&dir)? {
            Some(m) if m.paired == paired => m,
            Some(_) => {
                return Err(Error::Options(
                    "cannot change the axes of an existing matrix".into(),
                ))
            }
            None => {
                opts.placement.validate(opts.lanes)?;
                let m = Manifest {
                    paired,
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
            Catalog::new(paired)
        } else {
            let data = fs::read(dir.join(catalog_file(manifest.catalog_seq)))?;
            Catalog::decode(check_crc(&data)?, paired)?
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
            paired,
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

    fn lane_of(&self, row: RowId, col: ColumnId) -> usize {
        self.placement.lane(self.lanes_n, row, col & !INDEX)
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
        self.commit_inner(tx, &mut ())
    }

    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn benchmark_commit(&self, tx: Tx, timings: &mut crate::CommitTimings) -> Result<()> {
        self.commit_inner(tx, timings)
    }

    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn benchmark_sync_commit(&self, tx: Tx) -> Result<crate::SyncTimings> {
        if self.opts.durability != Durability::Sync {
            return Err(Error::Invalid(
                "sync timing requires Durability::Sync".into(),
            ));
        }
        let mut timings = crate::SyncTimings::default();
        self.commit_inner(tx, &mut timings)?;
        Ok(timings)
    }

    fn commit_inner(&self, tx: Tx, probe: &mut impl Probe) -> Result<()> {
        self.check()?;

        // Reject the whole transaction before interning any names.
        for op in &tx.ops {
            if self.paired && op.row == op.col {
                return Err(Error::Invalid(
                    "the diagonal is maintained by the store".into(),
                ));
            }
            if matches!(op.value, Some(Value::Float(x)) if !x.is_finite()) {
                return Err(Error::Invalid("cell numbers must be finite".into()));
            }
        }
        let ts = {
            let _gate = read(&self.gate);
            self.check()?;
            let applied = {
                let cat = read(&self.catalog);
                let planned = plan(Cat::Shared(&cat), &tx.ops);
                match planned {
                    Some(b) => self.apply(b, probe)?,
                    None => {
                        drop(cat);
                        let mut cat = write(&self.catalog);
                        let b = plan(Cat::Exclusive(&mut cat), &tx.ops)
                            .expect("an exclusive catalog plans every operation");
                        self.apply(b, probe)?
                    }
                }
            };
            match applied {
                Some((ts, end)) => {
                    probe
                        .commit_log(&self.wal, end)
                        .inspect_err(|_| self.poison())?;
                    Some(ts)
                }
                None => None,
            }
        };
        if let Some(ts) = ts {
            probe.measure(Stage::Wait, || self.clock.wait(ts));
        }
        self.seal_if_full()
    }

    fn lock_lanes(&self, ids: &[usize]) -> Vec<RwLockWriteGuard<'_, Lane>> {
        let mut guards = Vec::with_capacity(ids.len());
        // A single paired edit can touch up to four lanes. A writer parked
        // on its last lane can otherwise hold up unrelated edits on its
        // first one. Keep retries bounded even when a lane stays busy.
        if self.paired && self.opts.durability == Durability::Write && (2..=4).contains(&ids.len())
        {
            for _ in 0..64 {
                if try_lanes(&self.lanes, ids, &mut guards) {
                    return guards;
                }
                std::thread::yield_now();
            }
        }
        guards.extend(ids.iter().map(|&i| write(&self.lanes[i])));
        guards
    }

    /// Locks the lanes the batch writes (in ascending order), drops
    /// deletions of cells that do not exist, logs the batch and adds its
    /// versions. Returns the commit timestamp and the end of the log
    /// record, or `None` if nothing was left.
    fn apply(&self, mut b: Batch, probe: &mut impl Probe) -> Result<Option<(Ts, u64)>> {
        // Acquire every possible destination once, in a global order. A
        // mirrored pair and both of its index entries share their lanes.
        // Lock before pruning deletes so new names always have their
        // counter lanes locked, including a set followed by a remove.
        let mut ids = Vec::new();
        for &(r, c) in b.cells.keys() {
            ids.push(self.lane_of(r, c));
            if self.paired {
                ids.extend([self.lane_of(c, r), self.lane_of(r, r), self.lane_of(c, c)]);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut guards = probe.measure(Stage::Lanes, || self.lock_lanes(&ids));
        let slot = |lane: usize| ids.binary_search(&lane).expect("the lane is locked");
        b.cells
            .retain(|&(r, c), v| v.is_some() || guards[slot(self.lane_of(r, c))].exists(r, c));
        if b.is_empty() {
            return Ok(None);
        }

        if self.paired {
            // Use the newest state *under the locks*, even if a concurrent
            // earlier commit has not advanced the global snapshot yet.
            b.reconcile(|r, c| guards[slot(self.lane_of(r, c))].get(r, c, Ts::MAX))?;
        }
        // The record's number is the commit timestamp: taken under the
        // lanes, so writes to one cell get timestamps in the order they
        // are logged, and without a counter of its own.
        let (end, ts) = probe
            .measure(Stage::Append, || self.wal.append(&b.encode()))
            .inspect_err(|_| self.poison())?;
        // Taken under the lanes, so it is fresh and the memtable keeps few
        // versions; an older one would only keep more.
        let horizon = self.readers.horizon(&self.clock);
        let before: usize = guards.iter().map(|g| g.mem_cells()).sum();
        for ((r, c), cell) in b.cells {
            guards[slot(self.lane_of(r, c))].put(r, c, ts, cell, horizon);
        }
        let after: usize = guards.iter().map(|g| g.mem_cells()).sum();
        self.mem_cells.fetch_add(after - before, Ordering::Relaxed);
        // Ended before the lanes are let go: the next writer of these lanes
        // then finds this commit ended, and does not wait for it while the
        // lock's release wakes it.
        probe.measure(Stage::Publish, || self.clock.end(ts));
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
        #[cfg(test)]
        crate::recovery::checkpoint("seal-after-rotation");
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
        #[cfg(test)]
        crate::recovery::checkpoint("seal-before-manifest");
        Manifest {
            paired: self.paired,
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
        #[cfg(test)]
        crate::recovery::checkpoint("seal-after-manifest");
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
        #[cfg(test)]
        crate::recovery::checkpoint("compact-before-manifest");
        Manifest {
            paired: self.paired,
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
        #[cfg(test)]
        crate::recovery::checkpoint("compact-after-manifest");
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
        out.retain(|(col, _)| *col < INDEX);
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

    fn value_at(&self, row: RowId, col: ColumnId, snap: Ts) -> Option<Value> {
        read(&self.lanes[self.lane_of(row, col)])
            .get(row, col, snap)
            .cloned()
    }

    /// The cell at a named coordinate. On a paired matrix (x, x) is
    /// the count of peers whose values differ, including missing reports.
    pub fn get(&self, row: &str, col: &str) -> Result<Option<Value>> {
        let cat = read(&self.catalog);
        let (Some(row), Some(col)) = (cat.rows.id(row), cat.cols().id(col)) else {
            return Ok(None);
        };
        let snap = self.snapshot();
        Ok(self.value_at(row, col, snap.ts))
    }

    pub fn row_id(&self, name: &str) -> Option<RowId> {
        read(&self.catalog).rows.id(name)
    }

    pub fn column_id(&self, name: &str) -> Option<ColumnId> {
        read(&self.catalog).cols().id(name)
    }

    /// Every live public cell as (row, column), at one snapshot.
    pub fn cell_ids(&self) -> Vec<(RowId, ColumnId)> {
        let cat = read(&self.catalog);
        let snap = self.snapshot();
        let mut out = Vec::new();
        for row in 0..cat.rows.len() as RowId {
            for (col, _) in self.row_cells(row, snap.ts) {
                out.push((row, col));
            }
        }
        out
    }

    pub fn row(&self, name: &str) -> Option<EntityView> {
        let cat = read(&self.catalog);
        let row = cat.rows.id(name)?;
        let cells = {
            let snap = self.snapshot();
            self.row_cells(row, snap.ts)
        };
        if cells.is_empty() {
            return None;
        }
        Some(EntityView {
            name: name.into(),
            fields: cells
                .into_iter()
                .map(|(c, v)| (cat.cols().name(c).to_owned(), v))
                .collect(),
        })
    }

    fn mirror_at(&self, a: RowId, b: RowId, ts: Ts) -> Mirror {
        let lane = self.lane_of(a, b);
        if lane == self.lane_of(b, a) {
            // Symmetric placements only need one lock for the pair.
            let lane = read(&self.lanes[lane]);
            Mirror {
                forward: lane.get(a, b, ts).cloned(),
                reverse: lane.get(b, a, ts).cloned(),
            }
        } else {
            Mirror {
                forward: self.value_at(a, b, ts),
                reverse: self.value_at(b, a, ts),
            }
        }
    }

    /// Read both statements at the same instant, in caller order.
    pub fn mirror(&self, a: &str, b: &str) -> Result<Mirror> {
        if !self.paired || a == b {
            return Err(Error::Invalid(
                "mirror requires two distinct names in a paired matrix".into(),
            ));
        }
        let cat = read(&self.catalog);
        let (Some(a), Some(b)) = (cat.rows.id(a), cat.rows.id(b)) else {
            return Ok(Mirror {
                forward: None,
                reverse: None,
            });
        };
        let snap = self.snapshot();
        Ok(self.mirror_at(a, b, snap.ts))
    }

    /// Keep a single registration alive until all lane reads finish. The
    /// catalog guard fixes the mapping from the common axis to peer names.
    fn paired_read<T: Default>(
        &self,
        name: &str,
        query: impl FnOnce(&Catalog, RowId, Ts) -> Result<T>,
    ) -> Result<T> {
        if !self.paired {
            return Err(Error::Invalid("this query requires a paired matrix".into()));
        }
        let cat = read(&self.catalog);
        let Some(id) = cat.rows.id(name) else {
            return Ok(T::default());
        };
        let snap = self.snapshot();
        query(&cat, id, snap.ts)
    }

    /// List differing pairs from the index. Index reads and both statements
    /// use one timestamp, even across a concurrent seal or correction.
    pub fn diagonal(&self, name: &str) -> Result<Vec<Difference>> {
        self.paired_read(name, |cat, id, ts| {
            if self.value_at(id, id, ts) == Some(Value::Int(0)) {
                return Ok(Vec::new());
            }
            Ok(self.indexed_at(cat, id, ts))
        })
    }

    /// Benchmark candidate. The catalog size minus this site is an upper
    /// bound on the number of partners, even for one-sided statements.
    /// Both the decision and the chosen read share a single snapshot.
    #[cfg(feature = "bench-internals")]
    #[doc(hidden)]
    pub fn benchmark_diagonal(&self, name: &str) -> Result<(bool, Vec<Difference>)> {
        self.paired_read(name, |cat, id, ts| {
            let Some(Value::Int(count)) = self.value_at(id, id, ts) else {
                return Err(corrupt("missing disagreement count"));
            };
            if count == 0 {
                return Ok((false, Vec::new()));
            }
            if count >= 1024 && count >= ((cat.rows.len() as i64 - 1) * 4 + 4) / 5 {
                Ok((true, self.scanned_at(cat, id, ts)))
            } else {
                Ok((false, self.indexed_at(cat, id, ts)))
            }
        })
    }

    fn indexed_at(&self, cat: &Catalog, id: RowId, ts: Ts) -> Vec<Difference> {
        let mut out = Vec::new();
        for lane in self.lanes.iter() {
            let view = read(lane).column_view(INDEX | id, ts);
            view.for_each(|peer, _| {
                out.push(Difference {
                    peer: cat.rows.name(peer).to_owned(),
                    values: self.mirror_at(id, peer, ts),
                });
            });
        }
        out.sort_unstable_by(|a, b| a.peer.cmp(&b.peer));
        out
    }

    /// Read both axes at one snapshot, keyed by peer. Returns every peer
    /// with at least one statement, including matches. The read-only count
    /// and private index entries are excluded. Requires a paired matrix.
    pub fn row_and_column(&self, name: &str) -> Result<BTreeMap<String, Mirror>> {
        self.paired_read(name, |cat, id, ts| {
            let mut out = BTreeMap::new();
            self.visit_pairs_at(id, ts, |peer, values| {
                out.insert(cat.rows.name(peer).to_owned(), values);
            });
            Ok(out)
        })
    }

    /// Read both directions from the base cells without consulting the
    /// count or index. Same ordering and semantics as [`Self::diagonal`].
    pub fn scan_differences(&self, name: &str) -> Result<Vec<Difference>> {
        self.paired_read(name, |cat, id, ts| Ok(self.scanned_at(cat, id, ts)))
    }

    fn scanned_at(&self, cat: &Catalog, id: RowId, ts: Ts) -> Vec<Difference> {
        let mut out = Vec::new();
        self.visit_pairs_at(id, ts, |peer, values| {
            if values.forward != values.reverse {
                out.push(Difference {
                    peer: cat.rows.name(peer).to_owned(),
                    values,
                });
            }
        });
        out.sort_unstable_by(|a, b| a.peer.cmp(&b.peer));
        out
    }

    /// Independent, sparse full outer join by numeric ID. A differences-only
    /// scan only looks up the names of peers that differ.
    fn visit_pairs_at(&self, id: RowId, ts: Ts, mut visit: impl FnMut(RowId, Mirror)) {
        let mut forward: HashMap<_, _> = self
            .row_cells(id, ts)
            .into_iter()
            .filter(|(peer, _)| *peer != id)
            .collect();
        for (peer, reverse) in self.column_parts_at(id, ts).into_iter().flatten() {
            if peer != id {
                visit(
                    peer,
                    Mirror {
                        forward: forward.remove(&peer),
                        reverse: Some(reverse),
                    },
                );
            }
        }
        for (peer, value) in forward {
            visit(
                peer,
                Mirror {
                    forward: Some(value),
                    reverse: None,
                },
            );
        }
    }

    /// Diagnostic read. Check the stored count and the entire index against
    /// an independent scan at one snapshot, including when the count is zero.
    /// Returns the verified differences or [`Error::Corrupt`].
    pub fn verify_diagonal(&self, name: &str) -> Result<Vec<Difference>> {
        self.paired_read(name, |cat, id, ts| {
            let scanned = self.scanned_at(cat, id, ts);
            if self.value_at(id, id, ts) != Some(Value::Int(scanned.len() as i64))
                || self.indexed_at(cat, id, ts) != scanned
            {
                return Err(corrupt("paired count or index disagrees with base cells"));
            }
            Ok(scanned)
        })
    }

    /// The caller holds the snapshot while executors copy column values.
    fn column_parts_at(&self, col: ColumnId, ts: Ts) -> Vec<Vec<(RowId, Value)>> {
        self.on_column(col, ts, |view| {
            let mut out = Vec::new();
            view.for_each(|r, v| out.push((r, v.clone())));
            out
        })
    }

    fn column_cells(&self, col: ColumnId) -> Vec<(RowId, Value)> {
        let snap = self.snapshot();
        let parts = self.column_parts_at(col, snap.ts);
        drop(snap);
        let mut cells: Vec<(RowId, Value)> = parts.into_iter().flatten().collect();
        cells.sort_unstable_by_key(|&(r, _)| r);
        cells
    }

    /// The live public cells of a column, in row creation order.
    pub fn column(&self, name: &str) -> Result<Vec<(String, Value)>> {
        let Some(col) = self.column_id(name) else {
            return Ok(Vec::new());
        };
        let cells = self.column_cells(col);
        let cat = read(&self.catalog);
        Ok(cells
            .into_iter()
            .map(|(r, v)| (cat.rows.name(r).to_owned(), v))
            .collect())
    }

    /// Aggregate numeric statements at one snapshot. A paired diagonal
    /// counts differences and must never be added to the statements.
    pub fn aggregate(&self, name: &str) -> Result<Aggregate> {
        Ok(self
            .column_id(name)
            .map(|col| self.aggregate_col(col))
            .unwrap_or_default())
    }

    fn aggregate_col(&self, col: ColumnId) -> Aggregate {
        let snap = self.snapshot();
        let paired = self.paired;
        self.on_column(col, snap.ts, move |view| {
            let mut a = Aggregate::default();
            view.for_each(|row, v| {
                if paired && row == col {
                    return;
                }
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
            (cat.rows.len(), cat.cols().len())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_lane_releases_the_whole_partial_set() {
        let lanes: Vec<_> = (0..4).map(|_| RwLock::new(Lane::default())).collect();
        let ids = [0, 2, 3];
        let mut guards = Vec::new();
        let busy = read(&lanes[3]);
        assert!(!try_lanes(&lanes, &ids, &mut guards));
        assert!(guards.is_empty());
        assert!(lanes[0].try_write().is_ok());
        assert!(lanes[2].try_write().is_ok());
        drop(busy);
        assert!(try_lanes(&lanes, &ids, &mut guards));
        assert_eq!(guards.len(), ids.len());
        for id in ids {
            assert!(matches!(
                lanes[id].try_read(),
                Err(TryLockError::WouldBlock)
            ));
        }
        assert!(lanes[1].try_write().is_ok());
    }

    #[test]
    fn verification_detects_a_bad_counter_and_a_stale_marker() {
        let dir = std::env::temp_dir().join(format!("diagonal-verify-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let db = Store::open_paired(&dir, Options::default()).unwrap();
        let mut tx = Tx::new();
        tx.set("A", "B", 7);
        db.commit(tx).unwrap();
        let a = db.row_id("A").unwrap();
        let b = db.row_id("B").unwrap();
        let expected = db.diagonal("A").unwrap();

        // Inject bad derived cells in this isolated store's memory only.
        let inject = |r, c, value| {
            let ts = db.clock.visible() + 1;
            write(&db.lanes[db.lane_of(r, c)]).put(r, c, ts, Some(value), ts - 1);
            db.clock.end(ts);
        };
        inject(a, a, Value::Int(0));
        assert!(db.diagonal("A").unwrap().is_empty());
        assert_eq!(db.scan_differences("A").unwrap(), expected);
        assert!(matches!(db.verify_diagonal("A"), Err(Error::Corrupt(_))));

        // Both directions now match, but the original marker is still live.
        inject(b, a, Value::Int(7));
        assert!(db.scan_differences("A").unwrap().is_empty());
        assert!(matches!(db.verify_diagonal("A"), Err(Error::Corrupt(_))));
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_manifest_is_rejected_before_replay() {
        let old = seal_crc(b"DGM1".to_vec());
        assert!(matches!(Manifest::decode(&old), Err(Error::Options(msg)) if msg.contains("DGM1")));
    }
}
