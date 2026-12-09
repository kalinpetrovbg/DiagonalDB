//! Phase 1c: the agent-memory workload of Phase 1b on DiagonalDB and on
//! PostgreSQL with JSONB and pgvector, the same records and the same
//! questions. Run with `--features postgres` and a running server:
//!
//! ```text
//! cargo run --release -p diagonal-bench --features postgres -- postgres [--pg "host=... user=..."]
//! ```

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Instant;

use diagonal_store::{Durability, Key, Options, Placement, Store};
use postgres::{Client, NoTls};

use crate::engine::{self, Customer, FIRST_DAY};
use crate::workload::Rng;
use crate::{dur, rate};

const RUNS: usize = 20;
const PICKS: usize = 20_000;

const SCHEMA: &str = "
CREATE EXTENSION IF NOT EXISTS vector;
DROP TABLE IF EXISTS customers, edges, usage;
CREATE TABLE customers (
    id text PRIMARY KEY, name text, plan text, balance bigint, active boolean,
    profile jsonb, ticket jsonb, embedding vector(32));
CREATE TABLE edges (src text, label text, dst text, PRIMARY KEY (src, label, dst));
CREATE INDEX edges_dst ON edges (dst, label);
CREATE TABLE usage (customer text, day int, value bigint, PRIMARY KEY (customer, day));
CREATE INDEX usage_day ON usage (day);
";

/// Everything about one customer as one JSON text, in one round trip.
pub(crate) const ROW_SQL: &str = "
SELECT json_build_object(
  'id', c.id,
  'fields', json_build_object('active', c.active, 'balance', c.balance, 'name', c.name,
                              'plan', c.plan, 'profile', c.profile, 'ticket', c.ticket),
  'edges', (SELECT json_object_agg(label, targets)
            FROM (SELECT label, json_agg(dst ORDER BY dst) AS targets
                  FROM edges WHERE src = c.id GROUP BY label) e),
  'vectors', json_build_object('embedding', c.embedding::text::json),
  'history', json_build_object('usage', (SELECT json_object_agg(day, value ORDER BY day)
                                         FROM usage WHERE customer = c.id))
)::text
FROM customers c WHERE c.id = $1";

/// What one database measured.
#[derive(Default)]
struct Side {
    /// Seconds until everything is loaded and ready (DiagonalDB: sealed and
    /// compacted; Postgres: indexes built online, then `ANALYZE`).
    load: f64,
    disk: u64,
    row: f64,
    row_p99: f64,
    row_parallel: f64,
    get: f64,
    in_edges: f64,
    buyers: usize,
    sum: f64,
    day: f64,
    nearest: f64,
    nearest_ids: Vec<String>,
    column: f64,
}

fn vector_text(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    format!("[{}]", parts.join(","))
}

fn mean_time(mut f: impl FnMut()) -> f64 {
    f();
    let t = Instant::now();
    for _ in 0..RUNS {
        f();
    }
    t.elapsed().as_secs_f64() / RUNS as f64
}

fn diagonal(data: &[Customer], picks: &[String], query: &[f32], threads: usize) -> Side {
    let dir = std::env::temp_dir().join("diagonaldb-pgcompare");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        lanes: 16,
        placement: Placement::Shapes(1),
        seal_threshold: 1 << 20,
        log_limit: 64 << 20,
        max_tiles: 8,
        durability: Durability::Write,
    };
    let db = Store::open(&dir, opts).expect("open");
    let t = Instant::now();
    engine::load(&db, data);
    db.seal().expect("seal");
    db.compact().expect("compact");
    let mut side = Side {
        load: t.elapsed().as_secs_f64(),
        disk: engine::disk_bytes(&dir),
        ..Side::default()
    };
    // Read right after loading, in the same process, as a live server would.
    let db = db;
    // The same output as Postgres gives: the whole entity as JSON text.
    let read = |name: &str| db.row(name).expect("entity").to_json().to_string().len();
    for p in picks.iter().take(2_000) {
        read(p);
    }
    (side.row, side.row_p99) = engine::time_each(picks.len(), |i| assert!(read(&picks[i]) > 0));
    let t = Instant::now();
    std::thread::scope(|s| {
        for k in 0..threads {
            let read = &read;
            s.spawn(move || {
                for p in picks.iter().skip(k).step_by(threads) {
                    assert!(read(p) > 0);
                }
            });
        }
    });
    side.row_parallel = picks.len() as f64 / t.elapsed().as_secs_f64();
    side.get = engine::time_each(picks.len(), |i| {
        assert!(db.get(&picks[i], "plan").unwrap().is_some())
    })
    .0;
    side.in_edges = mean_time(|| side.buyers = db.in_edges("product/0", "bought").len());
    side.sum =
        mean_time(|| assert_eq!(db.aggregate("balance").unwrap().count as usize, data.len()));
    let day = Key::Series {
        name: "usage".into(),
        bucket: FIRST_DAY + 3,
    };
    side.day = mean_time(|| assert_eq!(db.aggregate_of(&day).count as usize, data.len()));
    let mut ids = Vec::new();
    side.nearest = mean_time(|| {
        ids = db
            .nearest("embedding", query, 10)
            .into_iter()
            .map(|(e, _)| e)
            .collect()
    });
    side.nearest_ids = ids;
    side.column = mean_time(|| assert_eq!(db.column("plan").unwrap().len(), data.len()));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    side
}

struct PgExtra {
    version: String,
    roundtrip: f64,
    server_row: f64,
    server_get: f64,
    hnsw_build: f64,
    hnsw_query: f64,
    hnsw_recall: usize,
}

fn copy(tx: &mut postgres::Transaction, table: &str, text: &str) -> Result<(), postgres::Error> {
    let mut w = tx.copy_in(format!("COPY {table} FROM STDIN").as_str())?;
    w.write_all(text.as_bytes()).expect("copy stream");
    w.finish()?;
    Ok(())
}

/// Creates the Phase 1c schema and loads the data set, 1000 customers per
/// transaction, then `ANALYZE`. Returns the seconds it took.
pub(crate) fn load_postgres(
    client: &mut Client,
    data: &[Customer],
) -> Result<f64, postgres::Error> {
    client.batch_execute(SCHEMA)?;
    let t = Instant::now();
    for chunk in data.chunks(1000) {
        let (mut c, mut e, mut u) = (String::new(), String::new(), String::new());
        for x in chunk {
            let active = if x.active { "t" } else { "f" };
            let v = vector_text(&x.embedding);
            let _ = writeln!(
                c,
                "{}\t{}\t{}\t{}\t{active}\t{}\t{}\t{v}",
                x.id, x.name, x.plan, x.balance, x.profile, x.ticket
            );
            for b in &x.bought {
                let _ = writeln!(e, "{}\tbought\t{b}", x.id);
            }
            if let Some(r) = &x.referred {
                let _ = writeln!(e, "{}\treferred\t{r}", x.id);
            }
            for (d, val) in x.usage.iter().enumerate() {
                let _ = writeln!(u, "{}\t{}\t{val}", x.id, FIRST_DAY + d as i64);
            }
        }
        let mut tx = client.transaction()?;
        copy(&mut tx, "customers", &c)?;
        copy(&mut tx, "edges", &e)?;
        copy(&mut tx, "usage", &u)?;
        tx.commit()?;
    }
    client.batch_execute("ANALYZE")?;
    Ok(t.elapsed().as_secs_f64())
}

fn postgres(
    conn: &str,
    data: &[Customer],
    picks: &[String],
    query: &[f32],
    threads: usize,
) -> Result<(Side, PgExtra), postgres::Error> {
    let mut client = Client::connect(conn, NoTls)?;
    let mut side = Side {
        load: load_postgres(&mut client, data)?,
        ..Side::default()
    };
    let disk: i64 = client
        .query_one(
            "SELECT (pg_total_relation_size('customers') + pg_total_relation_size('edges')
                    + pg_total_relation_size('usage'))::bigint",
            &[],
        )?
        .get(0);
    side.disk = disk as u64;
    let version: String = client
        .query_one(
            "SELECT split_part(version(), ' ', 2) || ' + pgvector ' || extversion
             FROM pg_extension WHERE extname = 'vector'",
            &[],
        )?
        .get(0);

    // The same reads inside the server, without a client round trip per
    // entity: what Postgres itself costs.
    client.batch_execute(&format!(
        "CREATE OR REPLACE FUNCTION bench_rows(ids text[]) RETURNS bigint LANGUAGE plpgsql AS $f$
         DECLARE total bigint := 0; t text; i text;
         BEGIN FOREACH i IN ARRAY ids LOOP t := ({}); total := total + length(t); END LOOP;
         RETURN total; END $f$;
         CREATE OR REPLACE FUNCTION bench_gets(ids text[]) RETURNS bigint LANGUAGE plpgsql AS $f$
         DECLARE total bigint := 0; t text; i text;
         BEGIN FOREACH i IN ARRAY ids LOOP t := (SELECT plan FROM customers WHERE id = i);
         total := total + length(t); END LOOP; RETURN total; END $f$;",
        ROW_SQL.replace("$1", "i")
    ))?;
    let ids: Vec<String> = picks.to_vec();
    let server = |c: &mut Client, f: &str| -> Result<f64, postgres::Error> {
        let sql = format!("SELECT {f}($1)");
        c.query_one(sql.as_str(), &[&ids])?;
        let t = Instant::now();
        let total: i64 = c.query_one(sql.as_str(), &[&ids])?.get(0);
        assert!(total > 0);
        Ok(ids.len() as f64 / t.elapsed().as_secs_f64())
    };
    let server_row = server(&mut client, "bench_rows")?;
    let server_get = server(&mut client, "bench_gets")?;

    let one = client.prepare("SELECT 1")?;
    let roundtrip = engine::time_each(PICKS, |_| {
        client.query_one(&one, &[]).unwrap();
    })
    .0;

    let row = client.prepare(ROW_SQL)?;
    let read = |c: &mut Client, name: &String| -> usize {
        c.query_one(&row, &[name])
            .unwrap()
            .get::<_, String>(0)
            .len()
    };
    for p in picks.iter().take(2_000) {
        read(&mut client, p);
    }
    (side.row, side.row_p99) =
        engine::time_each(picks.len(), |i| assert!(read(&mut client, &picks[i]) > 0));
    let t = Instant::now();
    std::thread::scope(|s| {
        for k in 0..threads {
            s.spawn(move || {
                let mut c = Client::connect(conn, NoTls).expect("connect");
                let row = c.prepare(ROW_SQL).expect("prepare");
                for p in picks.iter().skip(k).step_by(threads) {
                    let text: String = c.query_one(&row, &[p]).unwrap().get(0);
                    assert!(!text.is_empty());
                }
            });
        }
    });
    side.row_parallel = picks.len() as f64 / t.elapsed().as_secs_f64();

    let get = client.prepare("SELECT plan FROM customers WHERE id = $1")?;
    side.get = engine::time_each(picks.len(), |i| {
        let plan: Option<String> = client.query_one(&get, &[&picks[i]]).unwrap().get(0);
        assert!(plan.is_some());
    })
    .0;
    let in_edges = client.prepare("SELECT src FROM edges WHERE dst = $1 AND label = 'bought'")?;
    side.in_edges = mean_time(|| {
        side.buyers = client.query(&in_edges, &[&"product/0"]).unwrap().len();
    });
    let n = data.len() as i64;
    side.sum = mean_time(|| {
        let r = client
            .query_one(
                "SELECT count(balance), sum(balance)::bigint FROM customers",
                &[],
            )
            .unwrap();
        assert_eq!(r.get::<_, i64>(0), n);
    });
    let day = (FIRST_DAY + 3) as i32;
    side.day = mean_time(|| {
        let r = client
            .query_one(
                "SELECT count(*), sum(value)::bigint FROM usage WHERE day = $1",
                &[&day],
            )
            .unwrap();
        assert_eq!(r.get::<_, i64>(0), n);
    });
    let q = vector_text(query);
    let nearest_sql = "SELECT id FROM customers ORDER BY embedding <=> $1::text::vector LIMIT 10";
    let nearest = |c: &mut Client| -> Vec<String> {
        c.query(nearest_sql, &[&q])
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    let mut ids = Vec::new();
    side.nearest = mean_time(|| ids = nearest(&mut client));
    side.nearest_ids = ids.clone();
    side.column = mean_time(|| {
        let rows = client.query("SELECT id, plan FROM customers", &[]).unwrap();
        assert_eq!(rows.len(), data.len());
    });

    // The approximate index a Postgres user would add for vectors.
    let t = Instant::now();
    client.batch_execute(
        "SET maintenance_work_mem = '512MB';
         CREATE INDEX customers_hnsw ON customers USING hnsw (embedding vector_cosine_ops)",
    )?;
    let hnsw_build = t.elapsed().as_secs_f64();
    let mut approx = Vec::new();
    let hnsw_query = mean_time(|| approx = nearest(&mut client));
    let hnsw_recall = approx.iter().filter(|e| ids.contains(e)).count();
    Ok((
        side,
        PgExtra {
            version,
            roundtrip,
            server_row,
            server_get,
            hnsw_build,
            hnsw_query,
            hnsw_recall,
        },
    ))
}

/// "2.4× DiagonalDB" or "1.3× Postgres": who is faster and by how much.
/// `higher_is_better` for rates, not for times.
fn lead(d: f64, p: f64, higher_is_better: bool) -> String {
    let (ratio, who) = match (higher_is_better, d >= p) {
        (true, true) => (d / p, "DiagonalDB"),
        (true, false) => (p / d, "Postgres"),
        (false, true) => (d / p, "Postgres"),
        (false, false) => (p / d, "DiagonalDB"),
    };
    if ratio < 1.1 {
        "even".to_string()
    } else {
        format!("{ratio:.1}× {who}")
    }
}

pub fn run(scale: usize, conn: &str) {
    let customers = 100_000 / scale;
    let products = 5_000;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let data = engine::generate(customers, products);
    let mut rng = Rng::new(9);
    let picks: Vec<String> = (0..PICKS)
        .map(|_| format!("customer/{}", rng.below(customers)))
        .collect();
    let mut rng = Rng::new(11);
    let query: Vec<f32> = (0..engine::DIMS).map(|_| rng.unit() as f32 - 0.5).collect();

    let d = diagonal(&data, &picks, &query, threads);
    let (p, extra) = match postgres(conn, &data, &picks, &query, threads) {
        Ok(r) => r,
        Err(e) => {
            let detail = e
                .as_db_error()
                .map_or(String::new(), |d| format!(": {}", d.message()));
            eprintln!("postgres: {e}{detail}");
            std::process::exit(1);
        }
    };
    assert_eq!(d.buyers, p.buyers, "both databases hold the same edges");
    let overlap = d
        .nearest_ids
        .iter()
        .filter(|e| p.nearest_ids.contains(e))
        .count();

    println!("## DiagonalDB vs PostgreSQL: agent memory\n");
    println!(
        "{customers} customers in all five shapes (as in Phase 1b), the same records in both. \
         DiagonalDB: `shapes w=1`, 16 lanes, embedded. PostgreSQL {}: three tables \
         (customers with JSONB and `vector(32)`, edges, usage), indexes created before loading, \
         unix socket, `fsync` and `synchronous_commit` off. {threads} hardware threads.\n",
        extra.version
    );
    println!("| question | DiagonalDB | PostgreSQL | lead |");
    println!("|---|---|---|---|");
    let time_row = |name: &str, a: f64, b: f64| {
        println!(
            "| {name} | {} | {} | {} |",
            dur(a * 1e6),
            dur(b * 1e6),
            lead(a, b, false)
        )
    };
    let rate_row = |name: &str, a: f64, b: f64| {
        println!(
            "| {name} | {} | {} | {} |",
            rate(a),
            rate(b),
            lead(a, b, true)
        )
    };
    time_row(
        "load everything (1000 customers per transaction)",
        d.load,
        p.load,
    );
    println!(
        "| disk | {:.0} MB | {:.0} MB | {} |",
        d.disk as f64 / 1e6,
        p.disk as f64 / 1e6,
        lead(d.disk as f64, p.disk as f64, false)
            .replace("DiagonalDB", "DiagonalDB smaller")
            .replace("Postgres", "Postgres smaller")
    );
    rate_row("whole entity as JSON, 1 thread", d.row, p.row);
    time_row("whole entity, p99", d.row_p99 / 1e6, p.row_p99 / 1e6);
    rate_row(
        &format!("whole entity as JSON, {threads} threads"),
        d.row_parallel,
        p.row_parallel,
    );
    rate_row("one field of one entity", d.get, p.get);
    rate_row(
        "whole entity, Postgres server side only",
        d.row,
        extra.server_row,
    );
    rate_row(
        "one field, Postgres server side only",
        d.get,
        extra.server_get,
    );
    time_row(
        &format!("who bought the top product ({} buyers)", d.buyers),
        d.in_edges,
        p.in_edges,
    );
    time_row("sum of balance over all customers", d.sum, p.sum);
    time_row("sum of one day of usage", d.day, p.day);
    time_row("10 nearest embeddings, exact", d.nearest, p.nearest);
    time_row("one field of every entity (`plan`)", d.column, p.column);
    println!();
    println!(
        "Postgres round-trip floor (`SELECT 1`): {}. Exact nearest results agree on {overlap}/10. \
         With an HNSW index (built in {}), Postgres answers nearest in {} with recall {}/10.\n",
        rate(extra.roundtrip),
        dur(extra.hnsw_build * 1e6),
        dur(extra.hnsw_query * 1e6),
        extra.hnsw_recall
    );
}
