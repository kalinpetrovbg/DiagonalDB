use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use diagonal_store::{Durability, Error, Options, Placement, Store, Tx, Value};

const PLACEMENTS: [Placement; 4] = [
    Placement::Diagonal,
    Placement::Banded(2),
    Placement::ByRow,
    Placement::PairHash,
];

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let p = std::env::temp_dir().join(format!("diagonaldb-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn opts(placement: Placement) -> Options {
    Options {
        lanes: 4,
        placement,
        seal_threshold: usize::MAX,
        log_limit: u64::MAX,
        max_tiles: 8,
        durability: Durability::Write,
    }
}

#[test]
fn literal_columns_are_independent() {
    for placement in PLACEMENTS {
        let dir = TempDir::new(&format!("plain-{placement}"));
        let db = Store::open(&dir.0, opts(placement)).unwrap();
        let mut tx = Tx::new();
        tx.set("a", "p", 0)
            .set("a", "p.x", 1)
            .set("a", "p[0]", Value::Null)
            .set("b", "p.x", 2.5)
            .remove("a", "p")
            .set("a", "p.x", 3);
        db.commit(tx).unwrap();
        let row = db.row("a").unwrap();
        assert_eq!(row.fields.len(), 2);
        assert_eq!(row.fields["p[0]"], Value::Null);
        assert_eq!(db.get("a", "p").unwrap(), None);
        assert_eq!(
            db.column("p.x").unwrap(),
            vec![("a".into(), Value::Int(3)), ("b".into(), Value::Float(2.5))]
        );
        let a = db.aggregate("p.x").unwrap();
        assert_eq!(
            (a.count, a.sum, a.min, a.max),
            (2, 5.5, Some(2.5), Some(3.0))
        );
        assert!(db.diagonal("a").is_err());
        assert!(db.scan_differences("a").is_err());
        assert!(db.row_and_column("a").is_err());
        assert!(db.verify_diagonal("a").is_err());
    }
}

/// Random writes and deletes, sealed, compacted and reopened, checked
/// against a plain map.
#[test]
fn survives_seal_compaction_and_reopen() {
    for placement in PLACEMENTS {
        let dir = TempDir::new(&format!("durable-{placement}"));
        let mut o = opts(placement);
        o.max_tiles = 3;
        let mut model: BTreeMap<(String, String), Value> = BTreeMap::new();
        let mut seed = 7u64;
        let mut next = move |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let check = |db: &Store, model: &BTreeMap<(String, String), Value>| {
            for e in 0..60 {
                let name = format!("e/{e}");
                for f in 0..8 {
                    let path = format!("f{f}");
                    assert_eq!(
                        db.get(&name, &path).unwrap(),
                        model.get(&(name.clone(), path.clone())).cloned(),
                        "{placement} {name} {path}"
                    );
                }
            }
            let column: Vec<(String, Value)> = db.column("f3").unwrap();
            let expected = model.iter().filter(|((_, p), _)| p == "f3").count();
            assert_eq!(column.len(), expected, "{placement}");
        };
        {
            let db = Store::open(&dir.0, o).unwrap();
            for round in 0..12 {
                let mut tx = Tx::new();
                for _ in 0..80 {
                    let e = format!("e/{}", next(60));
                    let f = format!("f{}", next(8));
                    if next(4) == 0 {
                        tx.remove(&e, &f);
                        model.remove(&(e, f));
                    } else {
                        let v = Value::Int(next(1000) as i64);
                        tx.set(&e, &f, v.clone());
                        model.insert((e, f), v);
                    }
                }
                db.commit(tx).unwrap();
                if round % 3 == 2 {
                    db.seal().unwrap();
                }
                check(&db, &model);
            }
            assert!(db.stats().lanes.iter().all(|l| l.tiles <= 3), "{placement}");
        }
        let db = Store::open(&dir.0, o).unwrap();
        check(&db, &model);
        db.compact().unwrap();
        check(&db, &model);
        assert!(db.stats().lanes.iter().all(|l| l.tiles <= 1));
        drop(db);
        let db = Store::open(&dir.0, o).unwrap();
        check(&db, &model);
    }
}

/// Automatic compaction merges the small recent tiles of a lane among
/// themselves and keeps their deletions, which still hide cells of the
/// large base tile it leaves alone.
#[test]
fn small_recent_tiles_merge_without_the_base() {
    let dir = TempDir::new("tiered");
    let mut o = opts(Placement::ByRow);
    o.max_tiles = 3;
    let check = |db: &Store| {
        for k in 0..16 {
            assert_eq!(db.get(&format!("e/{k}"), "x").unwrap(), None);
            assert_eq!(
                db.get(&format!("e/{}", 100 + k), "x").unwrap(),
                Some(Value::Int(-1))
            );
        }
        assert_eq!(db.aggregate("x").unwrap().count, 384);
    };
    {
        let db = Store::open(&dir.0, o).unwrap();
        let mut tx = Tx::new();
        for e in 0..400 {
            tx.set(&format!("e/{e}"), "x", e);
        }
        db.commit(tx).unwrap();
        db.seal().unwrap();
        // Each round adds a two-cell tile to one lane. A lane's third one
        // takes it past `max_tiles`: the three are merged, the base stays;
        // the fourth is added after them.
        for k in 0..16 {
            let mut tx = Tx::new();
            tx.remove(&format!("e/{k}"), "x")
                .set(&format!("e/{}", 100 + k), "x", -1);
            db.commit(tx).unwrap();
            db.seal().unwrap();
        }
        let stats = db.stats();
        assert!(stats.lanes.iter().all(|l| l.tiles == 3), "{stats:?}");
        assert_eq!(stats.cells(), 400 + 4 * 8);
        check(&db);
    }
    let db = Store::open(&dir.0, o).unwrap();
    check(&db);
    db.compact().unwrap();
    assert_eq!(db.stats().cells(), 384);
    check(&db);
}

#[test]
fn a_torn_log_tail_is_cut_off() {
    let dir = TempDir::new("torn");
    let wal = dir.0.join("wal-0000000001.log");
    {
        let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
        let mut tx = Tx::new();
        tx.set("a", "x", 1);
        db.commit(tx).unwrap();
        let first = fs::metadata(&wal).unwrap().len();
        let mut tx = Tx::new();
        tx.set("b", "x", 2);
        db.commit(tx).unwrap();
        drop(db);
        // A crash in the middle of writing the second record.
        let f = fs::OpenOptions::new().write(true).open(&wal).unwrap();
        f.set_len(first + 5).unwrap();
    }
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
    assert_eq!(db.get("b", "x").unwrap(), None);
    let mut tx = Tx::new();
    tx.set("c", "x", 3);
    db.commit(tx).unwrap();
    drop(db);
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("c", "x").unwrap(), Some(Value::Int(3)));
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
}

/// A crash after a seal's manifest was written but before the log was
/// emptied: replaying the old log over the new tiles must be harmless.
#[test]
fn replaying_an_already_sealed_log_is_harmless() {
    let dir = TempDir::new("replay");
    let wal = dir.0.join("wal-0000000001.log");
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    let mut tx = Tx::new();
    tx.set("a", "x", 1).set("a", "note", "b").set("b", "y", "z");
    db.commit(tx).unwrap();
    let mut tx = Tx::new();
    tx.remove("b", "y");
    db.commit(tx).unwrap();
    let log = fs::read(&wal).unwrap();
    db.seal().unwrap();
    drop(db);
    fs::write(&wal, &log).unwrap();
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
    assert_eq!(db.get("b", "y").unwrap(), None);
    assert_eq!(db.get("a", "note").unwrap(), Some(Value::from("b")));
    assert_eq!(db.stats().entities, 2);
    let mut tx = Tx::new();
    tx.set("c", "x", 3);
    db.commit(tx).unwrap();
    db.seal().unwrap();
    drop(db);
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("c", "x").unwrap(), Some(Value::Int(3)));
}

#[test]
fn leftovers_of_an_interrupted_seal_are_removed() {
    let dir = TempDir::new("orphans");
    {
        let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
        let mut tx = Tx::new();
        tx.set("a", "x", 1);
        db.commit(tx).unwrap();
        db.seal().unwrap();
    }
    let orphan_tile = dir.0.join("lane-000").join("tile-0000000099.dt");
    let orphan_catalog = dir.0.join("catalog-0000000099.bin");
    fs::write(&orphan_tile, b"junk").unwrap();
    fs::write(&orphan_catalog, b"junk").unwrap();
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert!(!orphan_tile.exists());
    assert!(!orphan_catalog.exists());
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
}

#[test]
fn the_layout_is_fixed_when_the_store_is_created() {
    let dir = TempDir::new("layout");
    drop(Store::open(&dir.0, opts(Placement::Banded(2))).unwrap());
    let mut other = opts(Placement::ByRow);
    other.lanes = 8;
    let db = Store::open(&dir.0, other).unwrap();
    assert_eq!(db.lanes(), 4);
    assert_eq!(db.placement(), Placement::Banded(2));

    let bad = TempDir::new("badlayout");
    assert!(matches!(
        Store::open(&bad.0, opts(Placement::Banded(3))),
        Err(Error::Options(_))
    ));
}

/// The point of the diagonal: one very wide entity is spread over every
/// lane instead of filling one.
#[test]
fn the_diagonal_spreads_a_wide_entity() {
    for (placement, max_imbalance) in [
        (Placement::Diagonal, 1.01),
        (Placement::Banded(2), 2.01),
        (Placement::ByRow, 4.0),
    ] {
        let dir = TempDir::new(&format!("wide-{placement}"));
        let db = Store::open(&dir.0, opts(placement)).unwrap();
        let mut tx = Tx::new();
        for i in 0..1000 {
            tx.set("hub", &format!("n/{i}"), i);
        }
        db.commit(tx).unwrap();
        db.seal().unwrap();
        let stats = db.stats();
        assert_eq!(stats.cells(), 1000);
        assert!(
            stats.imbalance() <= max_imbalance,
            "{placement}: {}",
            stats.imbalance()
        );
        assert_eq!(db.row("hub").unwrap().fields.len(), 1000);
    }
}

/// Logs of earlier versions are one file, `wal.log`: it is replayed and
/// deleted by the first seal.
#[test]
fn a_single_file_log_of_earlier_versions_is_read() {
    let dir = TempDir::new("legacy");
    {
        let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
        let mut tx = Tx::new();
        tx.set("a", "x", 1);
        db.commit(tx).unwrap();
    }
    fs::rename(dir.0.join("wal-0000000001.log"), dir.0.join("wal.log")).unwrap();
    {
        let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
        assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
        let mut tx = Tx::new();
        tx.set("b", "x", 2);
        db.commit(tx).unwrap();
    }
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
    assert_eq!(db.get("b", "x").unwrap(), Some(Value::Int(2)));
    db.seal().unwrap();
    assert!(!dir.0.join("wal.log").exists());
    drop(db);
    let db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
    assert_eq!(db.get("b", "x").unwrap(), Some(Value::Int(2)));
}

#[test]
fn the_diagonal_is_derived_and_private_index_cells_are_invisible() {
    for placement in PLACEMENTS {
        let dir = TempDir::new(&format!("paired-{placement}"));
        let db = Store::open_paired(&dir.0, opts(placement)).unwrap();
        assert_eq!(db.get("A", "A").unwrap(), None);
        assert!(db.row_and_column("A").unwrap().is_empty());
        assert!(db.scan_differences("A").unwrap().is_empty());
        assert!(db.verify_diagonal("A").unwrap().is_empty());
        let mut tx = Tx::new();
        tx.set("A", "B", "14:00")
            .set("B", "A", "15:00")
            .set("C", "A", Value::Null)
            .set("D", "A", 1)
            .set("A", "D", 0)
            .set("A", "D", 1);
        db.commit(tx).unwrap();
        assert_eq!(db.row_id("A"), db.column_id("A"));
        assert_eq!(db.get("A", "A").unwrap(), Some(2.into()));
        assert_eq!(db.get("D", "D").unwrap(), Some(0.into()));
        let diffs = db.diagonal("A").unwrap();
        assert_eq!(db.scan_differences("A").unwrap(), diffs);
        assert_eq!(db.verify_diagonal("A").unwrap(), diffs);
        let pairs = db.row_and_column("A").unwrap();
        assert_eq!(
            pairs.keys().map(String::as_str).collect::<Vec<_>>(),
            ["B", "C", "D"]
        );
        assert_eq!(pairs["C"].forward, None);
        assert_eq!(pairs["C"].reverse, Some(Value::Null));
        assert_eq!(pairs["D"].forward, pairs["D"].reverse);
        assert_eq!(
            diffs.iter().map(|d| d.peer.as_str()).collect::<Vec<_>>(),
            ["B", "C"]
        );
        assert_eq!(diffs[0].values.forward, Some("14:00".into()));
        assert_eq!(diffs[0].values.reverse, Some("15:00".into()));
        assert_eq!(diffs[1].values.forward, None);
        assert_eq!(diffs[1].values.reverse, Some(Value::Null));
        assert_eq!(db.mirror("C", "A").unwrap().forward, Some(Value::Null));
        assert_eq!(db.cell_ids().len(), 9);
        assert_eq!(db.row("A").unwrap().fields.len(), 3);
        assert_eq!(db.column("A").unwrap().len(), 4);
        let mut bad = Tx::new();
        bad.set("X", "Y", 3).remove("A", "A");
        assert!(matches!(db.commit(bad), Err(Error::Invalid(_))));
        assert_eq!(db.row_id("X"), None);
        let mut bad = Tx::new();
        bad.set("A", "A", 0);
        assert!(db.commit(bad).is_err());
        assert_eq!(db.get("A", "A").unwrap(), Some(2.into()));
        let mut tx = Tx::new();
        tx.set("A", "B", "15:00").remove("C", "A").remove("C", "A");
        db.commit(tx).unwrap();
        for n in ["A", "B", "C", "D"] {
            assert_eq!(db.get(n, n).unwrap(), Some(0.into()));
            assert!(db.diagonal(n).unwrap().is_empty());
        }
        drop(db);
        assert!(matches!(
            Store::open(&dir.0, opts(placement)),
            Err(Error::Options(_))
        ));
    }
}

/// Independently recompute the full matrix transpose after batches containing
/// both directions, repeated edits, matched nulls, missing values and deletes.
#[test]
fn paired_index_matches_a_full_scan_through_seals_and_recovery() {
    const N: usize = 11;
    let names: Vec<_> = (0..N).map(|i| format!("p{i:02}")).collect();
    for placement in PLACEMENTS {
        let dir = TempDir::new(&format!("oracle-{placement}"));
        let o = opts(placement);
        let mut db = Store::open_paired(&dir.0, o).unwrap();
        let mut expected = vec![vec![None; N]; N];
        let mut seed = 43_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as usize % n
        };
        for round in 0..60 {
            let mut tx = Tx::new();
            for _ in 0..28 {
                let i = next(N);
                let j = (i + 1 + next(N - 1)) % N;
                let v = match next(6) {
                    0 | 1 => None,
                    2 => Some(Value::Null),
                    3 => Some(Value::Float(1.0)),
                    n => Some(Value::Int(n as i64 - 3)),
                };
                match &v {
                    Some(v) => tx.set(&names[i], &names[j], v.clone()),
                    None => tx.remove(&names[i], &names[j]),
                };
                expected[i][j] = v;
            }
            db.commit(tx).unwrap();
            if round % 4 == 0 {
                db.seal().unwrap();
            }
            if round % 13 == 0 {
                db.compact().unwrap();
            }
            if round % 7 == 0 {
                drop(db);
                db = Store::open_paired(&dir.0, o).unwrap();
            }
            for (i, name) in names.iter().enumerate() {
                let peers: Vec<_> = (0..N)
                    .filter(|&j| expected[i][j] != expected[j][i])
                    .collect();
                let got = db.diagonal(name).unwrap();
                assert_eq!(got, db.scan_differences(name).unwrap());
                assert_eq!(got, db.verify_diagonal(name).unwrap());
                let pairs = db.row_and_column(name).unwrap();
                assert!(!pairs.contains_key(name));
                for (j, peer) in names.iter().enumerate() {
                    let pair = pairs.get(peer);
                    assert_eq!(
                        pair.is_some(),
                        expected[i][j].is_some() || expected[j][i].is_some()
                    );
                    if let Some(pair) = pair {
                        assert_eq!(pair.forward, expected[i][j]);
                        assert_eq!(pair.reverse, expected[j][i]);
                    }
                }
                assert_eq!(got.len(), peers.len(), "{placement} round {round} / {name}");
                if expected[i].iter().any(Option::is_some)
                    || expected.iter().any(|r| r[i].is_some())
                {
                    assert_eq!(
                        db.get(name, name).unwrap(),
                        Some(Value::Int(peers.len() as i64))
                    );
                }
                for (d, j) in got.iter().zip(peers) {
                    assert_eq!(d.peer, names[j]);
                    assert_eq!(d.values.forward, expected[i][j]);
                    assert_eq!(d.values.reverse, expected[j][i]);
                }
            }
        }
    }
}

#[test]
fn paired_aggregates_measure_statements_and_skip_counts() {
    let dir = TempDir::new("paired-aggregate");
    let o = opts(Placement::Diagonal);
    let db = Store::open_paired(&dir.0, o).unwrap();
    let mut tx = Tx::new();
    tx.set("A", "B", 170)
        .set("C", "B", 120)
        .set("D", "B", 190)
        .remove("D", "B");
    db.commit(tx).unwrap();
    assert_eq!(db.get("B", "B").unwrap(), Some(2.into()));
    let values = db.aggregate("B").unwrap();
    assert_eq!((values.count, values.sum), (2, 290.0));
    assert_eq!(db.get("D", "D").unwrap(), Some(0.into()));
    assert_eq!(db.get("D", "B").unwrap(), None);
    drop(db);
    let db = Store::open_paired(&dir.0, o).unwrap();
    assert_eq!(db.get("D", "D").unwrap(), Some(0.into()));
    assert_eq!(db.diagonal("B").unwrap().len(), 2);
}

#[test]
fn mirrored_pairs_share_one_lane_and_dense_runs_cover_every_lane() {
    for n in [3, 8, 15] {
        for a in 0..n as u32 {
            let mut visits = vec![0; n];
            for b in 0..n as u32 {
                for p in [Placement::Diagonal, Placement::PairHash] {
                    assert_eq!(p.lane(n, a, b), p.lane(n, b, a));
                }
                visits[Placement::Diagonal.lane(n, a, b)] += 1;
            }
            assert_eq!(visits, vec![1; n]);
        }
    }
}
