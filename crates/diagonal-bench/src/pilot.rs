//! Replay small, unquoted warehouse reports in an isolated paired store.
//! Each batch is one transaction. Each site speaks only for its own row.
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;

use diagonal_store::{Options, Store, Tx, Value};

use crate::engine::BenchDir;
use crate::paired::scan;

const EXAMPLE: &str = include_str!("../data/warehouse.csv");
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default)]
struct Batch<'a> {
    tx: Tx,
    sites: BTreeSet<&'a str>,
}

fn batches(text: &str) -> Result<BTreeMap<u32, Batch<'_>>> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next() != Some("batch,reporter,peer,cases") {
        return Err("expected header batch,reporter,peer,cases".into());
    }
    let mut out = BTreeMap::<u32, Batch>::new();
    for (i, line) in lines.enumerate() {
        let n = i + 2;
        let mut fields = line.split(',').map(str::trim);
        let batch: u32 = fields
            .next()
            .unwrap_or("")
            .parse()
            .map_err(|_| format!("line {n} has an invalid batch number"))?;
        let site = fields.next().unwrap_or("");
        let peer = fields.next().unwrap_or("");
        let cases: i64 = fields
            .next()
            .unwrap_or("")
            .parse()
            .map_err(|_| format!("line {n} needs an integer case count"))?;
        if batch == 0 || out.last_key_value().is_some_and(|(&last, _)| batch < last) {
            return Err(format!("line {n} needs a positive, nondecreasing batch number").into());
        }
        if site.is_empty()
            || peer.is_empty()
            || site == peer
            || line.contains('"')
            || cases < 0
            || fields.next().is_some()
        {
            return Err(format!(
                "line {n} needs two distinct unquoted site names and a nonnegative count"
            )
            .into());
        }
        let edits = out.entry(batch).or_default();
        edits.sites.extend([site, peer]);
        edits.tx.set(site, peer, cases);
    }
    if out.is_empty() {
        return Err("provide at least one report".into());
    }
    Ok(out)
}

fn display(value: &Option<Value>) -> String {
    value
        .as_ref()
        .map_or_else(|| "missing".into(), ToString::to_string)
}

/// Reading both directions with separate calls is safe here because this
/// replay runs on one thread and finishes each batch before checking it.
fn inspect(db: &Store, batch: u32, sites: &BTreeSet<&str>) -> Result<usize> {
    let mut pairs = 0;
    println!("Batch {batch}");
    for &name in sites {
        let differences = db.diagonal(name)?;
        if differences != scan(db, name)
            || db.get(name, name)? != Some(Value::Int(differences.len() as i64))
        {
            return Err(format!("index check failed for {name} in batch {batch}").into());
        }
        println!("  {name}  {}", differences.len());
        for d in differences {
            // Each difference is visible at both endpoints. Print it once.
            if name < d.peer.as_str() {
                pairs += 1;
                println!(
                    "    {name} / {}    {} / {}",
                    d.peer,
                    display(&d.values.forward),
                    display(&d.values.reverse)
                );
            }
        }
    }
    println!("  Unresolved pairs  {pairs}\n");
    Ok(pairs)
}

fn replay(text: &str) -> Result<Vec<usize>> {
    let batches = batches(text)?;
    let dir = BenchDir::new();
    let mut db = Store::open_paired(&dir.0, Options::default())?;
    let mut counts = Vec::new();
    let mut sites = BTreeSet::new();
    for (batch, edits) in batches {
        sites.extend(edits.sites);
        db.commit(edits.tx)?;
        db.seal()?;
        drop(db);
        db = Store::open_paired(&dir.0, Options::default())?;
        counts.push(inspect(&db, batch, &sites)?);
    }
    Ok(counts)
}

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [] => replay(EXAMPLE)?,
        [path] => replay(&std::fs::read_to_string(path)?)?,
        _ => return Err("usage: pilot [reports.csv]".into()),
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrections_survive_reopening() {
        assert_eq!(replay(EXAMPLE).unwrap(), [2, 1, 0]);
    }

    #[test]
    fn rejects_bad_batches_before_writing() {
        for rows in [
            "",
            "1,A,A,5",
            "1,A,B,-5",
            "1,A,B,5,6",
            "1,A,B,",
            "2,A,B,5\n1,B,A,5",
        ] {
            assert!(batches(&format!("batch,reporter,peer,cases\n{rows}")).is_err());
        }
    }
}
