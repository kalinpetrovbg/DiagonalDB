use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use diagonal_store::{Error, Json, Options, Placement, Store, Tx, Value};

const PLACEMENTS: [Placement; 3] = [Placement::Diagonal, Placement::Banded(2), Placement::ByRow];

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
        max_tiles: 8,
        sync: false,
    }
}

fn json(text: &str) -> Json {
    Json::parse(text).unwrap()
}

#[test]
fn fields_documents_and_edges_in_one_matrix() {
    for placement in PLACEMENTS {
        let dir = TempDir::new(&format!("mixed-{placement}"));
        let mut db = Store::open(&dir.0, opts(placement)).unwrap();
        let ticket = json(r#"{"status":"open","items":[{"sku":"A7","qty":2}],"tags":[]}"#);
        let mut tx = Tx::new();
        tx.set("customer/42", "name", "Ana")
            .set("customer/42", "plan", "pro")
            .set("customer/42", "balance", 120)
            .set_doc("customer/42", "ticket", ticket.clone())
            .link("customer/42", "bought", "product/9")
            .link_with("customer/7", "bought", "product/9", 3)
            .set("customer/7", "balance", 30.5)
            .link("customer/42", "referred", "customer/7");
        db.commit(tx).unwrap();

        assert_eq!(
            db.get("customer/42", "plan").unwrap(),
            Some(Value::from("pro"))
        );
        assert_eq!(
            db.get("customer/42", "ticket.items[0].sku").unwrap(),
            Some(Value::from("A7"))
        );
        assert_eq!(
            db.document("customer/42", "ticket").unwrap(),
            Some(ticket.clone())
        );

        let view = db.entity("customer/42").unwrap();
        assert_eq!(view.fields.get("name"), Some(&Json::Str("Ana".into())));
        assert_eq!(view.fields.get("ticket"), Some(&ticket));
        assert_eq!(view.edges["bought"], vec!["product/9".to_string()]);
        assert_eq!(view.edges["referred"], vec!["customer/7".to_string()]);
        assert!(view.to_json().to_string().contains(r#""id":"customer/42""#));

        assert_eq!(
            db.in_edges("product/9", "bought"),
            vec!["customer/42".to_string(), "customer/7".to_string()]
        );
        assert_eq!(
            db.out_edges("customer/7", Some("bought")),
            vec![("bought".into(), "product/9".into(), Value::Int(3))]
        );
        assert_eq!(db.out_edges("customer/42", None).len(), 2);
        assert!(
            db.entity("product/9").is_none(),
            "{placement}: no cells of its own"
        );

        let agg = db.aggregate("balance").unwrap();
        assert_eq!(agg.count, 2);
        assert_eq!(agg.sum, 150.5);
        assert_eq!(agg.min, Some(30.5));
        assert_eq!(agg.max, Some(120.0));
        assert_eq!(
            db.column("plan").unwrap(),
            vec![("customer/42".into(), Value::from("pro"))]
        );
        assert_eq!(db.aggregate("missing").unwrap().count, 0);
    }
}

#[test]
fn writes_replace_whole_subtrees() {
    let dir = TempDir::new("subtrees");
    let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    let e = "user/1";
    let mut tx = Tx::new();
    tx.set_doc(e, "p", json(r#"{"a":1,"b":{"c":2}}"#));
    db.commit(tx).unwrap();

    let mut tx = Tx::new();
    tx.set_doc(e, "p", json(r#"{"a":3}"#));
    db.commit(tx).unwrap();
    assert_eq!(db.document(e, "p").unwrap(), Some(json(r#"{"a":3}"#)));
    assert_eq!(db.get(e, "p.b.c").unwrap(), None);

    let mut tx = Tx::new();
    tx.set(e, "p", "closed");
    db.commit(tx).unwrap();
    assert_eq!(
        db.document(e, "p").unwrap(),
        Some(Json::Str("closed".into()))
    );

    // A child replaces a scalar ancestor.
    let mut tx = Tx::new();
    tx.set(e, "p.x", 1);
    db.commit(tx).unwrap();
    assert_eq!(db.document(e, "p").unwrap(), Some(json(r#"{"x":1}"#)));

    // Later operations in one transaction see earlier ones.
    let mut tx = Tx::new();
    tx.set_doc(e, "q", json(r#"{"a":1}"#))
        .set(e, "q.b", 2)
        .remove(e, "p");
    db.commit(tx).unwrap();
    assert_eq!(db.document(e, "q").unwrap(), Some(json(r#"{"a":1,"b":2}"#)));
    assert_eq!(db.document(e, "p").unwrap(), None);
    assert_eq!(db.entity(e).unwrap().fields, json(r#"{"q":{"a":1,"b":2}}"#));

    // Unlink removes the edge from both directions.
    let mut tx = Tx::new();
    tx.link(e, "follows", "user/2");
    db.commit(tx).unwrap();
    let mut tx = Tx::new();
    tx.unlink(e, "follows", "user/2");
    db.commit(tx).unwrap();
    assert!(db.in_edges("user/2", "follows").is_empty());
    assert!(db.out_edges(e, Some("follows")).is_empty());
}

#[test]
fn a_bad_path_changes_nothing() {
    let dir = TempDir::new("badpath");
    let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    let mut tx = Tx::new();
    tx.set("a", "ok", 1).set("b", "bad[", 2);
    assert!(matches!(db.commit(tx), Err(Error::Path(_))));
    assert_eq!(db.stats().entities, 0);
    assert_eq!(db.stats().wal_bytes, 0);
    assert!(db.get("x", "a[").is_err());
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
            let mut db = Store::open(&dir.0, o).unwrap();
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
        let mut db = Store::open(&dir.0, o).unwrap();
        check(&db, &model);
        db.compact().unwrap();
        check(&db, &model);
        assert!(db.stats().lanes.iter().all(|l| l.tiles <= 1));
        drop(db);
        let db = Store::open(&dir.0, o).unwrap();
        check(&db, &model);
    }
}

#[test]
fn a_torn_log_tail_is_cut_off() {
    let dir = TempDir::new("torn");
    let wal = dir.0.join("wal.log");
    {
        let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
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
    let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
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
    let wal = dir.0.join("wal.log");
    let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    let mut tx = Tx::new();
    tx.set("a", "x", 1)
        .link("a", "knows", "b")
        .set("b", "y", "z");
    db.commit(tx).unwrap();
    let mut tx = Tx::new();
    tx.remove("b", "y");
    db.commit(tx).unwrap();
    let log = fs::read(&wal).unwrap();
    db.seal().unwrap();
    drop(db);
    fs::write(&wal, &log).unwrap();
    let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
    assert_eq!(db.get("a", "x").unwrap(), Some(Value::Int(1)));
    assert_eq!(db.get("b", "y").unwrap(), None);
    assert_eq!(db.in_edges("b", "knows"), vec!["a".to_string()]);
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
        let mut db = Store::open(&dir.0, opts(Placement::Diagonal)).unwrap();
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
        let mut db = Store::open(&dir.0, opts(placement)).unwrap();
        let mut tx = Tx::new();
        for i in 0..1000 {
            tx.link("hub", "links", &format!("n/{i}"));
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
        assert_eq!(db.out_edges("hub", None).len(), 1000);
    }
}
