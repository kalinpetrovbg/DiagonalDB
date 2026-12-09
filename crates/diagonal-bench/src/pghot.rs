//! Phase 1d, PostgreSQL side of the hot-entity runs (see `hot.rs`).
//!
//! Two ways to keep a field that many clients update:
//! - **JSONB document**: `profile.live.<field>` inside the customer's row,
//!   the schema of Phase 1c. Every update rewrites the row.
//! - **one row per field**: a `live (entity, field, value)` table, the
//!   usual remedy for a hot row. Updates of different fields touch
//!   different rows.
//!
//! Writers run in a procedure that commits after each update, so the
//! numbers are what the server sustains, without a client round trip per
//! write.

use postgres::{Client, NoTls, SimpleQueryMessage};

use crate::engine::Customer;
use crate::hot::{together, Column, Plan};
use crate::pgcompare::{load_postgres, ROW_SQL};

const SETUP: &str = "
DROP TABLE IF EXISTS live;
CREATE TABLE live (entity text, field text, value bigint, PRIMARY KEY (entity, field));
UPDATE customers SET profile = profile || '{\"live\": {}}';

CREATE OR REPLACE PROCEDURE hot_doc(ents int, fields text[], secs float8, INOUT done bigint)
LANGUAGE plpgsql AS $$
DECLARE stop timestamptz := clock_timestamp() + make_interval(secs => secs); e text; f text;
BEGIN
  done := 0;
  WHILE clock_timestamp() < stop LOOP
    e := 'customer/' || floor(random() * ents)::int;
    f := fields[1 + floor(random() * array_length(fields, 1))::int];
    UPDATE customers SET profile = jsonb_set(profile, ARRAY['live', f], to_jsonb(done))
      WHERE id = e;
    COMMIT;
    done := done + 1;
  END LOOP;
END $$;

CREATE OR REPLACE PROCEDURE hot_kv(ents int, fields text[], secs float8, INOUT done bigint)
LANGUAGE plpgsql AS $$
DECLARE stop timestamptz := clock_timestamp() + make_interval(secs => secs); e text; f text;
BEGIN
  done := 0;
  WHILE clock_timestamp() < stop LOOP
    e := 'customer/' || floor(random() * ents)::int;
    f := fields[1 + floor(random() * array_length(fields, 1))::int];
    INSERT INTO live VALUES (e, f, done)
      ON CONFLICT (entity, field) DO UPDATE SET value = excluded.value;
    COMMIT;
    done := done + 1;
  END LOOP;
END $$;
";

/// A reader procedure: the whole entity as JSON text, again and again,
/// one short transaction per read. (A single long function would hold one
/// snapshot for the whole run, keep every dead version of the hot row
/// alive and slow the writers down; real readers do not do that.)
fn reader_sql(name: &str, row_sql: &str) -> String {
    format!(
        "CREATE OR REPLACE PROCEDURE {name}(target text, secs float8, INOUT done bigint)
         LANGUAGE plpgsql AS $f$
         DECLARE stop timestamptz := clock_timestamp() + make_interval(secs => secs); t text;
         BEGIN
           done := 0;
           WHILE clock_timestamp() < stop LOOP
             t := ({});
             COMMIT;
             done := done + 1;
           END LOOP;
         END $f$;",
        row_sql.replace("$1", "target")
    )
}

/// The first value of the first row of a simple query, as a number.
fn first_number(c: &mut Client, sql: &str) -> Result<f64, postgres::Error> {
    for m in c.simple_query(sql)? {
        if let SimpleQueryMessage::Row(r) = m {
            return Ok(r.get(0).and_then(|v| v.parse().ok()).expect("a number"));
        }
    }
    panic!("no row from {sql}");
}

fn fields_array(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
    format!("ARRAY[{}]::text[]", quoted.join(","))
}

/// Writes per second of `threads` connections running `procedure`.
fn writes(
    conn: &str,
    procedure: &str,
    entities: usize,
    fields: crate::hot::Fields,
    threads: usize,
    secs: f64,
) -> Result<f64, postgres::Error> {
    let clients = (0..threads)
        .map(|_| Client::connect(conn, NoTls).map(std::sync::Mutex::new))
        .collect::<Result<Vec<_>, _>>()?;
    let done = together(threads, |t| {
        let sql = format!(
            "CALL {procedure}({entities}, {}, {secs}, NULL)",
            fields_array(&fields.names(t))
        );
        let mut c = clients[t].lock().expect("client");
        first_number(&mut c, &sql)
    });
    Ok(done
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .sum::<f64>()
        / secs)
}

/// The mixed run: writers on their own fields of `customer/0` and readers
/// of the whole entity, at the same time.
fn mixed(
    conn: &str,
    procedure: &str,
    reader: &str,
    plan: &Plan,
) -> Result<(f64, f64), postgres::Error> {
    let (w, r) = plan.mixed;
    let secs = plan.secs;
    let clients = (0..w + r)
        .map(|_| Client::connect(conn, NoTls).map(std::sync::Mutex::new))
        .collect::<Result<Vec<_>, _>>()?;
    let done = together(w + r, |k| {
        let sql = if k < w {
            format!(
                "CALL {procedure}(1, {}, {secs}, NULL)",
                fields_array(&crate::hot::Fields::OwnPerWriter.names(k))
            )
        } else {
            format!("CALL {reader}('customer/0', {secs}, NULL)")
        };
        let mut c = clients[k].lock().expect("client");
        first_number(&mut c, &sql)
    });
    let done = done.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok((
        done[..w].iter().sum::<f64>() / secs,
        done[w..].iter().sum::<f64>() / secs,
    ))
}

/// Loads the data set, then runs the plan on both schemas. Returns the
/// server version and one column of numbers per schema.
pub(crate) fn measure(
    conn: &str,
    data: &[Customer],
    plan: &Plan,
) -> Result<(String, Vec<Column>), postgres::Error> {
    let mut client = Client::connect(conn, NoTls)?;
    load_postgres(&mut client, data)?;
    client.batch_execute(SETUP)?;
    client.batch_execute(&reader_sql("hot_reads_doc", ROW_SQL))?;
    client.batch_execute(&reader_sql(
        "hot_reads_kv",
        &ROW_SQL.replace(
            "'ticket', c.ticket)",
            "'ticket', c.ticket,
             'live', (SELECT json_object_agg(field, value) FROM live WHERE entity = c.id))",
        ),
    ))?;
    client.batch_execute("VACUUM ANALYZE")?;
    let version: String = client
        .query_one("SELECT split_part(version(), ' ', 2)", &[])?
        .get(0);
    let mut columns = Vec::new();
    for (name, procedure, reader) in [
        ("PostgreSQL, JSONB document", "hot_doc", "hot_reads_doc"),
        ("PostgreSQL, one row per field", "hot_kv", "hot_reads_kv"),
    ] {
        let mut out = Vec::new();
        for w in &plan.workloads {
            for &t in &plan.threads {
                client.batch_execute("VACUUM customers, live")?;
                out.push(writes(conn, procedure, w.entities, w.fields, t, plan.secs)?);
            }
        }
        client.batch_execute("VACUUM customers, live")?;
        let (wr, rd) = mixed(conn, procedure, reader, plan)?;
        out.extend([wr, rd]);
        columns.push((name.to_string(), out));
    }
    Ok((version, columns))
}
