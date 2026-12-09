//! Phase 1: the real storage engine (`diagonal-store`) on a synthetic
//! agent-memory data set: customers with fields, two JSON documents each,
//! and power-law "bought" edges to products. Wall-clock measurements.

use std::fs;
use std::path::Path;
use std::time::Instant;

use diagonal_store::{Json, Options, Placement, Store, Tx};

use crate::workload::{percentile, Rng, Zipf};
use crate::{dur, rate};

const PLANS: [&str; 4] = ["free", "basic", "pro", "enterprise"];
const CITIES: [&str; 6] = ["Sofia", "Plovdiv", "Varna", "Berlin", "Lisbon", "Austin"];

fn disk_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => disk_bytes(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}

fn load(db: &mut Store, customers: usize, products: usize) -> usize {
    let mut rng = Rng::new(5);
    let zipf = Zipf::new(products, 1.0);
    let mut ops = 0;
    for chunk in 0..customers.div_ceil(1000) {
        let mut tx = Tx::new();
        for c in chunk * 1000..((chunk + 1) * 1000).min(customers) {
            let id = format!("customer/{c}");
            tx.set(&id, "name", format!("Customer {c}"))
                .set(&id, "plan", PLANS[rng.below(PLANS.len())])
                .set(&id, "balance", rng.below(10_000) as i64)
                .set(&id, "active", rng.below(4) != 0);
            let profile = format!(
                r#"{{"age":{},"address":{{"city":"{}","zip":"{}"}},"tags":["t{}","t{}"]}}"#,
                18 + rng.below(60),
                CITIES[rng.below(CITIES.len())],
                1000 + rng.below(9000),
                rng.below(50),
                rng.below(50)
            );
            tx.set_doc(&id, "profile", Json::parse(&profile).expect("valid JSON"));
            let items: Vec<String> = (0..1 + rng.below(3))
                .map(|_| {
                    format!(
                        r#"{{"sku":"A{}","qty":{}}}"#,
                        rng.below(500),
                        1 + rng.below(5)
                    )
                })
                .collect();
            let ticket = format!(
                r#"{{"status":"{}","priority":{},"items":[{}]}}"#,
                if rng.below(3) == 0 { "open" } else { "closed" },
                1 + rng.below(3),
                items.join(",")
            );
            tx.set_doc(&id, "ticket", Json::parse(&ticket).expect("valid JSON"));
            for _ in 0..8 {
                tx.link(&id, "bought", &format!("product/{}", zipf.sample(&mut rng)));
            }
            if c > 0 && rng.below(10) < 3 {
                tx.link(&id, "referred", &format!("customer/{}", rng.below(c)));
            }
        }
        ops += tx.len();
        db.commit(tx).expect("commit");
    }
    ops
}

fn time_each(n: usize, mut f: impl FnMut(usize)) -> (f64, f64) {
    let mut lat = Vec::with_capacity(n);
    let start = Instant::now();
    for i in 0..n {
        let t = Instant::now();
        f(i);
        lat.push(t.elapsed().as_secs_f64() * 1e6);
    }
    let total = start.elapsed().as_secs_f64();
    (n as f64 / total, percentile(&mut lat, 99.0))
}

pub fn run(scale: usize) {
    let customers = 100_000 / scale;
    let products = 5_000;
    let lanes = 16;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!("## Engine: agent memory in the Entity Matrix\n");
    println!(
        "{customers} customers, each with 4 fields, a profile document, a ticket document, \
         8 `bought` edges to {products} products (Zipf 1.0) and sometimes a `referred` edge. \
         {lanes} lanes, `fsync` off, {threads} hardware threads. Wall-clock time.\n"
    );
    println!(
        "| placement | cells | ingest (cells) | seal + compact | disk / cell | lane imbalance | reopen | \
         entity read (1 thread) | entity p99 | entity read ({threads} threads) | field get | \
         in-edges of top product | `sum(balance)` |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for placement in [Placement::ByRow, Placement::Banded(4), Placement::Diagonal] {
        let dir = std::env::temp_dir().join(format!(
            "diagonaldb-bench-{}",
            placement.to_string().replace([' ', '='], "-")
        ));
        let _ = fs::remove_dir_all(&dir);
        let opts = Options {
            lanes,
            placement,
            seal_threshold: 1 << 20,
            max_tiles: 8,
            sync: false,
        };
        let mut db = Store::open(&dir, opts).expect("open");
        let t = Instant::now();
        load(&mut db, customers, products);
        let ingest = t.elapsed().as_secs_f64();
        let t = Instant::now();
        db.seal().expect("seal");
        db.compact().expect("compact");
        let sealing = t.elapsed().as_secs_f64();
        let stats = db.stats();
        let cells = stats.cells();
        let bytes = disk_bytes(&dir);
        drop(db);

        let t = Instant::now();
        let db = Store::open(&dir, opts).expect("reopen");
        let reopen = t.elapsed().as_secs_f64();

        let mut rng = Rng::new(9);
        let picks: Vec<String> = (0..20_000)
            .map(|_| format!("customer/{}", rng.below(customers)))
            .collect();
        let (entity_rate, entity_p99) = time_each(picks.len(), |i| {
            assert!(db.entity(&picks[i]).is_some());
        });
        let start = Instant::now();
        std::thread::scope(|s| {
            for t in 0..threads {
                let (db, picks) = (&db, &picks);
                s.spawn(move || {
                    for name in picks.iter().skip(t).step_by(threads) {
                        assert!(db.entity(name).is_some());
                    }
                });
            }
        });
        let parallel_rate = picks.len() as f64 / start.elapsed().as_secs_f64();
        let (get_rate, _) = time_each(picks.len(), |i| {
            assert!(db.get(&picks[i], "plan").unwrap().is_some());
        });
        let runs = 20;
        let t = Instant::now();
        let mut buyers = 0;
        for _ in 0..runs {
            buyers = db.in_edges("product/0", "bought").len();
        }
        let in_edges = t.elapsed().as_secs_f64() / runs as f64;
        let t = Instant::now();
        let mut agg = None;
        for _ in 0..runs {
            agg = Some(db.aggregate("balance").unwrap());
        }
        let sum_time = t.elapsed().as_secs_f64() / runs as f64;
        assert_eq!(agg.unwrap().count as usize, customers);
        println!(
            "| {placement} | {:.2}M | {} | {} | {:.1} B | {:.2}× | {} | {} | {} | {} | {} | {} ({buyers} buyers) | {} |",
            cells as f64 / 1e6,
            rate(cells as f64 / ingest),
            dur(sealing * 1e6),
            bytes as f64 / cells as f64,
            stats.imbalance(),
            dur(reopen * 1e6),
            rate(entity_rate),
            dur(entity_p99),
            rate(parallel_rate),
            rate(get_rate),
            dur(in_edges * 1e6),
            dur(sum_time * 1e6),
        );
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
    println!();
}
