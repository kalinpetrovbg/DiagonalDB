//! Single-process Linux capacity measurement. Each block contains 1,000
//! hubs and 500 peers. Each of their 500,000 pairs has two live reports.
use std::fs;
use std::time::Instant;

use diagonal_store::{Options, Store, Tx, Value};

use crate::engine::{disk_bytes, BenchDir};
use crate::workload::percentile;

const HUBS: usize = 1_000;
const PEERS: usize = 500;
const HOT: usize = 8;

fn memory() -> Result<(u64, u64), String> {
    let status = fs::read_to_string("/proc/self/status")
        .map_err(|e| format!("requires Linux process memory counters: {e}"))?;
    let kib = |key| {
        status
            .lines()
            .find_map(|s| s.strip_prefix(key))
            .and_then(|s| s.split_whitespace().next()?.parse().ok())
            .ok_or_else(|| format!("missing {key}"))
    };
    Ok((kib("VmRSS:")?, kib("VmHWM:")?))
}

fn hub(h: usize) -> String {
    format!("h{h:08}")
}
fn peer(p: usize) -> String {
    format!("p{p:08}")
}

// Each block has exactly five initial differences per hub. In the first
// hub, repeated writes alternate between equality and a fresh discrepancy.
fn reports(h: usize, p: usize) -> (i64, i64) {
    let sent = (h * PEERS + p % PEERS + 1) as i64;
    (sent, sent - i64::from((h + p).is_multiple_of(100)))
}

fn elapsed_us(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1e6
}

fn verify(db: &Store, hubs: usize, hot: &[i64; HOT]) {
    let peers = hubs.div_ceil(HUBS) * PEERS;
    assert_eq!(db.stats().entities, hubs + peers);
    // Enumerate the expected partners from the block geometry. Validate
    // every value, including matches invisible to the sparse index.
    for (is_hub, count, width) in [(true, hubs, PEERS), (false, peers, HUBS)] {
        for id in 0..count {
            let (name, first, last) = if is_hub {
                let first = id / HUBS * PEERS;
                (hub(id), first, first + width)
            } else {
                let first = id / PEERS * HUBS;
                (peer(id), first, (first + width).min(hubs))
            };
            let values = db.row_and_column(&name).unwrap();
            assert_eq!(values.len(), last - first);
            let mut unresolved = 0;
            for ((other, values), index) in values.iter().zip(first..last) {
                let (h, p) = if is_hub { (id, index) } else { (index, id) };
                assert_eq!(*other, if is_hub { peer(p) } else { hub(h) });
                let (mut sent, received) = reports(h, p);
                if h == 0 && p < HOT {
                    sent = hot[p];
                }
                unresolved += i64::from(sent != received);
                let (a, b) = if is_hub {
                    (sent, received)
                } else {
                    (received, sent)
                };
                assert_eq!(values.forward, Some(Value::Int(a)));
                assert_eq!(values.reverse, Some(Value::Int(b)));
            }
            assert_eq!(db.get(&name, &name).unwrap(), Some(Value::Int(unresolved)));
            assert_eq!(db.verify_diagonal(&name).unwrap().len() as i64, unresolved);
        }
    }
}

fn shape(args: &[String]) -> Result<(usize, usize), String> {
    let usage = "expected --quick or a number of millions from 1 to 1000";
    let [arg] = args else {
        return Err(usage.into());
    };
    if arg == "--quick" {
        return Ok((10, 32));
    }
    let n: usize = arg.parse().map_err(|_| usage)?;
    if !(1..=1000).contains(&n) {
        return Err(usage.into());
    }
    Ok((n * HUBS, 1024))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (hubs, updates) = shape(args)?;
    memory()?;
    let reports_count = hubs * 2 * PEERS;
    // Each loaded report needs a row ID, a value slot and a three-u32 row
    // index entry even before spare vector capacity, indexes or temporary data.
    let floor = reports_count as u64 * (16 + size_of::<Option<Value>>() as u64);
    if let Some(limit) = fs::read_to_string("/sys/fs/cgroup/memory.max")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        if floor > limit {
            return Err(format!("loaded reports alone require at least {floor} bytes, above the {limit} byte cgroup limit"));
        }
    }

    let dir = BenchDir::new();
    let db = Store::open_paired(&dir.0, Options::default()).unwrap();
    let mut batch = Vec::with_capacity(hubs);
    let load = Instant::now();
    for h in 0..hubs {
        let name = hub(h);
        let first = h / HUBS * PEERS;
        let mut tx = Tx::new();
        for p in first..first + PEERS {
            let other = peer(p);
            let (sent, received) = reports(h, p);
            tx.set(&name, &other, sent).set(&other, &name, received);
        }
        let start = Instant::now();
        db.commit(tx).unwrap();
        batch.push(elapsed_us(start));
    }
    let load_us = elapsed_us(load);

    let mut commits = Vec::with_capacity(updates);
    let mut reads = Vec::with_capacity(updates);
    let mut hot = std::array::from_fn(|p| reports(0, p).0);
    let name = hub(0);
    let edit = Instant::now();
    for i in 0..updates {
        let p = i % HOT;
        let (_, received) = reports(0, p);
        hot[p] = if (i / HOT).is_multiple_of(2) {
            -1 - i as i64
        } else {
            received
        };
        let mut tx = Tx::new();
        tx.set(&name, &peer(p), hot[p]);
        let start = Instant::now();
        db.commit(tx).unwrap();
        commits.push(elapsed_us(start));
        let start = Instant::now();
        let diffs = db.diagonal(&name).unwrap();
        reads.push(elapsed_us(start));
        let changed = hot
            .iter()
            .enumerate()
            .filter(|(p, v)| **v != reports(0, *p).1)
            .count();
        assert_eq!(diffs.len(), 4 + changed);
    }
    let edit_us = elapsed_us(edit);
    db.seal().unwrap();
    drop(db);
    let bytes = disk_bytes(&dir.0);
    let start = Instant::now();
    let db = Store::open_paired(&dir.0, Options::default()).unwrap();
    let reopen_us = elapsed_us(start);
    let (rss, _) = memory()?;
    verify(&db, hubs, &hot);
    let (_, peak) = memory()?;
    let batch99 = percentile(&mut batch, 99.0);
    let commit99 = percentile(&mut commits, 99.0);
    let read99 = percentile(&mut reads, 99.0);
    println!("reports,batches,updates,load_us,edit_us,batch_p99_us,commit_p99_us,read_p99_us,bytes,reopen_us,rss_kib,peak_kib,min_bytes");
    println!("{reports_count},{hubs},{updates},{load_us:.3},{edit_us:.3},{batch99:.3},{commit99:.3},{read99:.3},{bytes},{reopen_us:.3},{rss},{peak},{floor}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_shapes_and_bad_inputs() {
        assert_eq!(shape(&["1000".into()]).unwrap(), (1_000_000, 1024));
        assert_eq!(shape(&["--quick".into()]).unwrap(), (10, 32));
        for bad in ["0", "-2", "1001", "unknown"] {
            assert!(shape(&[bad.into()]).is_err());
        }
        assert!(shape(&[]).is_err());
    }
}
