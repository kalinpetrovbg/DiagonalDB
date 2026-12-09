//! Phase 1: the real storage engine (`diagonal-store`) on a synthetic
//! agent-memory data set: customers with fields, two JSON documents each,
//! and power-law "bought" edges to products. Wall-clock measurements.

use std::fs;
use std::path::Path;
use std::time::Instant;

use diagonal_store::{Durability, Json, Key, Options, Placement, Shape, Store, Tx};

use crate::workload::{percentile, Rng, Zipf};
use crate::{dur, rate};

const PLANS: [&str; 4] = ["free", "basic", "pro", "enterprise"];
pub(crate) const DIMS: usize = 32;
pub(crate) const DAYS: i64 = 7;
pub(crate) const FIRST_DAY: i64 = 20_430;
const CITIES: [&str; 6] = ["Sofia", "Plovdiv", "Varna", "Berlin", "Lisbon", "Austin"];

pub(crate) fn disk_bytes(dir: &Path) -> u64 {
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

/// One customer of the agent-memory data set, in all five shapes. The same
/// records are loaded into DiagonalDB and into PostgreSQL.
pub(crate) struct Customer {
    pub id: String,
    pub name: String,
    pub plan: &'static str,
    pub balance: i64,
    pub active: bool,
    /// JSON documents, as text.
    pub profile: String,
    pub ticket: String,
    /// Distinct `bought` targets, sorted.
    pub bought: Vec<String>,
    pub referred: Option<String>,
    pub embedding: Vec<f32>,
    /// Usage on days `FIRST_DAY ..`.
    pub usage: Vec<i64>,
}

/// The deterministic data set: `customers` customers buying from
/// `products` products with Zipf 1.0 popularity.
pub(crate) fn generate(customers: usize, products: usize) -> Vec<Customer> {
    let mut rng = Rng::new(5);
    let zipf = Zipf::new(products, 1.0);
    (0..customers)
        .map(|c| {
            let plan = PLANS[rng.below(PLANS.len())];
            let balance = rng.below(10_000) as i64;
            let active = rng.below(4) != 0;
            let profile = format!(
                r#"{{"age":{},"address":{{"city":"{}","zip":"{}"}},"tags":["t{}","t{}"]}}"#,
                18 + rng.below(60),
                CITIES[rng.below(CITIES.len())],
                1000 + rng.below(9000),
                rng.below(50),
                rng.below(50)
            );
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
            let mut bought: Vec<String> = (0..8)
                .map(|_| format!("product/{}", zipf.sample(&mut rng)))
                .collect();
            bought.sort();
            bought.dedup();
            let referred =
                (c > 0 && rng.below(10) < 3).then(|| format!("customer/{}", rng.below(c)));
            let embedding = (0..DIMS).map(|_| rng.unit() as f32 - 0.5).collect();
            let usage = (0..DAYS).map(|_| rng.below(500) as i64).collect();
            Customer {
                id: format!("customer/{c}"),
                name: format!("Customer {c}"),
                plan,
                balance,
                active,
                profile,
                ticket,
                bought,
                referred,
                embedding,
                usage,
            }
        })
        .collect()
}

/// Loads the data set, one transaction per 1000 customers.
pub(crate) fn load(db: &Store, data: &[Customer]) {
    for chunk in data.chunks(1000) {
        let mut tx = Tx::new();
        for c in chunk {
            let id = c.id.as_str();
            tx.set(id, "name", c.name.clone())
                .set(id, "plan", c.plan)
                .set(id, "balance", c.balance)
                .set(id, "active", c.active)
                .set_doc(id, "profile", Json::parse(&c.profile).expect("valid JSON"))
                .set_doc(id, "ticket", Json::parse(&c.ticket).expect("valid JSON"))
                .set_vector(id, "embedding", c.embedding.clone());
            for target in &c.bought {
                tx.link(id, "bought", target);
            }
            if let Some(r) = &c.referred {
                tx.link(id, "referred", r);
            }
            for (day, v) in c.usage.iter().enumerate() {
                tx.record(id, "usage", FIRST_DAY + day as i64, *v);
            }
        }
        db.commit(tx).expect("commit");
    }
}

pub(crate) fn time_each(n: usize, mut f: impl FnMut(usize)) -> (f64, f64) {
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
        "{customers} customers, each with all five shapes: 4 table fields, a profile and a ticket \
         document, 8 `bought` edges to {products} products (Zipf 1.0) and sometimes a `referred` \
         edge, a {DIMS}-dimension embedding and {DAYS} days of usage history. {lanes} lanes, \
         `fsync` off, {threads} hardware threads. Wall-clock time.\n"
    );
    let mut storage = vec![
        "| placement | lanes per row | cells | ingest (cells) | seal + compact | disk / cell | lane imbalance | reopen |".to_string(),
        "|---|---|---|---|---|---|---|---|".to_string(),
    ];
    let mut reads = vec![
        format!(
            "| placement | `row` (1 thread) | `row` p99 | `row` ({threads} threads) | `get` | \
             `in_edges` of top product | `aggregate(balance)` | one day of usage | \
             `nearest` k=10 | `shape(table)` |"
        ),
        "|---|---|---|---|---|---|---|---|---|---|".to_string(),
    ];
    let data = generate(customers, products);
    for placement in [Placement::ByRow, Placement::Diagonal, Placement::Shapes(1)] {
        let dir = std::env::temp_dir().join(format!(
            "diagonaldb-bench-{}",
            placement.to_string().replace([' ', '='], "-")
        ));
        let _ = fs::remove_dir_all(&dir);
        let opts = Options {
            lanes,
            placement,
            seal_threshold: 1 << 20,
            log_limit: 64 << 20,
            max_tiles: 8,
            durability: Durability::Write,
        };
        let db = Store::open(&dir, opts).expect("open");
        let t = Instant::now();
        load(&db, &data);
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
            assert!(db.row(&picks[i]).is_some());
        });
        let start = Instant::now();
        std::thread::scope(|s| {
            for t in 0..threads {
                let (db, picks) = (&db, &picks);
                s.spawn(move || {
                    for name in picks.iter().skip(t).step_by(threads) {
                        assert!(db.row(name).is_some());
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
        let day = Key::Series {
            name: "usage".into(),
            bucket: FIRST_DAY + 3,
        };
        let t = Instant::now();
        for _ in 0..runs {
            assert_eq!(db.aggregate_of(&day).count as usize, customers);
        }
        let day_time = t.elapsed().as_secs_f64() / runs as f64;
        let query: Vec<f32> = (0..DIMS).map(|_| rng.unit() as f32 - 0.5).collect();
        let t = Instant::now();
        for _ in 0..runs {
            assert_eq!(db.nearest("embedding", &query, 10).len(), 10);
        }
        let nearest_time = t.elapsed().as_secs_f64() / runs as f64;
        let t = Instant::now();
        assert_eq!(db.shape(Shape::Table).len(), customers);
        let shape_time = t.elapsed().as_secs_f64();
        let touched = db.stats().lanes.len().min(match placement {
            Placement::ByRow => 1,
            Placement::Shapes(w) => 5 * w,
            _ => lanes,
        });
        storage.push(format!(
            "| {placement} | {touched} | {:.2}M | {} | {} | {:.1} B | {:.2}× | {} |",
            cells as f64 / 1e6,
            rate(cells as f64 / ingest),
            dur(sealing * 1e6),
            bytes as f64 / cells as f64,
            stats.imbalance(),
            dur(reopen * 1e6),
        ));
        reads.push(format!(
            "| {placement} | {} | {} | {} | {} | {} ({buyers} buyers) | {} | {} | {} | {} |",
            rate(entity_rate),
            dur(entity_p99),
            rate(parallel_rate),
            rate(get_rate),
            dur(in_edges * 1e6),
            dur(sum_time * 1e6),
            dur(day_time * 1e6),
            dur(nearest_time * 1e6),
            dur(shape_time * 1e6),
        ));
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
    println!("### Writes and storage\n\n{}\n", storage.join("\n"));
    println!("### Reads\n\n{}\n", reads.join("\n"));
}
