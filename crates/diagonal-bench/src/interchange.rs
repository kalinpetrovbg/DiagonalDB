//! One published EIA-930 hour, followed by a separate fault-injection replay.
//! No network access or private source data is required at runtime.
use std::collections::BTreeMap;
use std::sync::Mutex;

use diagonal_store::{Difference, Durability, Mirror, Options, Store, Tx, Value};

use crate::engine::BenchDir;
use crate::hot::together;

type Site = &'static str;
type Reference = BTreeMap<(Site, Site), i64>;
const DATA: &str = include_str!("../data/interchange.csv");

#[derive(Clone, Copy, PartialEq, Eq)]
struct Report {
    site: Site,
    peer: Site,
    mwh: i64,
}

fn sample() -> Vec<Report> {
    let mut lines = DATA.lines();
    assert_eq!(lines.next(), Some("reporter,peer,mwh"));
    lines
        .map(|line| {
            let mut fields = line.split(',');
            let site = fields.next().unwrap();
            let peer = fields.next().unwrap();
            let mwh = fields.next().unwrap().parse().expect("signed integer MWh");
            assert!(site != peer && fields.next().is_none());
            Report { site, peer, mwh }
        })
        .collect()
}

// The API publishes values, not the order of submissions or revisions.
// Exercise three different, initially matching pairs. The final state must
// converge to the unchanged public data in every replay.
fn exercise(raw: &[Report], reference: &Reference) -> [Vec<Report>; 2] {
    let mut matches = raw
        .iter()
        .copied()
        .filter(|r| r.site < r.peer && reference.get(&(r.peer, r.site)) == Some(&r.mwh));
    let late = matches.next().unwrap();
    let correction = matches.next().unwrap();
    let duplicate = matches.next().unwrap();
    let mut first: Vec<_> = raw.iter().copied().filter(|r| *r != late).collect();
    first.iter_mut().find(|r| **r == correction).unwrap().mwh += 1;
    first.push(duplicate);
    [first, vec![late, correction]]
}

#[derive(Default)]
struct Writers {
    active: BTreeMap<Site, usize>,
    peak: usize,
}

impl Writers {
    // Count commit calls in flight at either endpoint, including lock waits.
    fn report(&mut self, r: Report, entering: bool) {
        for name in [r.site, r.peer] {
            let count = self.active.entry(name).or_default();
            if entering {
                *count += 1;
                self.peak = self.peak.max(*count);
            } else {
                *count -= 1;
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Order {
    Ascending,
    Descending,
    Concurrent,
}

fn submit(db: &Store, reports: &[Report], order: Order) -> usize {
    let mut groups = BTreeMap::<Site, Vec<Report>>::new();
    for &r in reports {
        groups.entry(r.site).or_default().push(r);
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    if matches!(order, Order::Descending) {
        groups.reverse();
    }
    let n = if matches!(order, Order::Concurrent) {
        4
    } else {
        1
    };
    let writers = Mutex::new(Writers::default());
    together(n, |worker| {
        // Only one thread writes a given reporter's row. Keep its edit order.
        for group in groups.iter().skip(worker).step_by(n) {
            for &r in group {
                let mut tx = Tx::new();
                tx.set(r.site, r.peer, r.mwh);
                writers.lock().unwrap().report(r, true);
                db.commit(tx).unwrap();
                writers.lock().unwrap().report(r, false);
            }
        }
    });
    writers.into_inner().unwrap().peak
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Summary {
    matched: usize,
    unequal: usize,
    one_sided: usize,
    peers: Vec<usize>,
    differences: Vec<usize>,
}

// This oracle reads only the original reports. Compare the entire union of
// both axes (including agreements), then the sorted discrepancy list and count.
fn check(db: &Store, reference: &Reference) -> Summary {
    let mut sites: BTreeMap<Site, BTreeMap<String, Mirror>> = BTreeMap::new();
    let mut stats = Summary::default();
    for (&(a, b), &value) in reference {
        let other = reference.get(&(b, a)).copied();
        for (site, peer, fwd, rev) in [(a, b, Some(value), other), (b, a, other, Some(value))] {
            sites.entry(site).or_default().insert(
                peer.to_owned(),
                Mirror {
                    forward: fwd.map(Value::Int),
                    reverse: rev.map(Value::Int),
                },
            );
        }
        match other {
            None => stats.one_sided += 1,
            Some(v) if a < b && value != v => stats.unequal += 1,
            Some(_) if a < b => stats.matched += 1,
            _ => {}
        }
    }
    assert_eq!(db.stats().entities, sites.len());
    for (name, pairs) in sites {
        assert_eq!(
            db.row_and_column(name).unwrap(),
            pairs,
            "base values for {name}"
        );
        stats.peers.push(pairs.len());
        let diffs: Vec<_> = pairs
            .into_iter()
            .filter(|(_, pair)| pair.forward != pair.reverse)
            .map(|(peer, values)| Difference { peer, values })
            .collect();
        assert_eq!(
            db.verify_diagonal(name).unwrap(),
            diffs,
            "differences for {name}"
        );
        stats.differences.push(diffs.len());
    }
    assert_eq!(
        stats.differences.iter().sum::<usize>(),
        2 * (stats.unequal + stats.one_sided)
    );
    stats
}

fn distribution(values: &[usize]) -> [usize; 3] {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    [50, 95, 100].map(|p| sorted[(sorted.len() * p).div_ceil(100) - 1])
}

fn replay(batches: &[Vec<Report>], order: Order, source: &Reference) -> Vec<Summary> {
    let dir = BenchDir::new();
    let opts = Options {
        durability: Durability::Write,
        ..Options::default()
    };
    let mut db = Store::open_paired(&dir.0, opts).unwrap();
    let mut reference = Reference::new();
    let mut results = Vec::new();
    for (i, batch) in batches.iter().enumerate() {
        let peak = submit(&db, batch, order);
        for r in batch {
            reference.insert((r.site, r.peer), r.mwh);
        }
        let stats = check(&db, &reference);
        db.seal().unwrap();
        db.compact().unwrap();
        drop(db);
        db = Store::open_paired(&dir.0, opts).unwrap();
        assert_eq!(stats, check(&db, &reference));
        // Two logical verification calls per site, before and after reopening.
        let reads = stats.peers.len() * 4;
        println!(
            "| {order:?} | {} | {} | {} | {} | {} | {} | {:.2} | {peak} |",
            i + 1,
            batch.len(),
            stats.matched,
            stats.unequal,
            stats.one_sided,
            reads,
            reads as f64 / batch.len() as f64
        );
        results.push(stats);
    }
    assert_eq!(
        &reference, source,
        "all injected changes must resolve to the original data"
    );
    results
}

fn trial(label: &str, batches: &[Vec<Report>], source: &Reference) -> Vec<Summary> {
    println!("\n## {label}\n");
    println!("| Reporters | Batch | Writes | Agree | Unequal | One-sided | Check reads | Reads/write | Peak writers/site |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    let baseline = replay(batches, Order::Ascending, source);
    for order in [Order::Descending, Order::Concurrent] {
        assert_eq!(baseline, replay(batches, order, source));
    }
    baseline
}

pub fn run() {
    let raw = sample();
    let source: Reference = raw.iter().map(|r| ((r.site, r.peer), r.mwh)).collect();
    assert_eq!(source.len(), raw.len(), "one report per directed pair");
    println!("# EIA-930 interchange, 2024-01-17T14, signed MWh");
    let actual = trial("Published sample", std::slice::from_ref(&raw), &source);
    let s = &actual[0];
    println!(
        "\n{} sites. Peers per site [p50, p95, max] {:?}. Differences per site {:?}.",
        s.peers.len(),
        distribution(&s.peers),
        distribution(&s.differences)
    );
    let injected = trial(
        "Simulated late report, correction and duplicate",
        &exercise(&raw, &source),
        &source,
    );
    assert_eq!(actual[0], injected[1]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_and_modified_reports_converge() {
        let raw = sample();
        let source: Reference = raw.iter().map(|r| ((r.site, r.peer), r.mwh)).collect();
        assert_eq!(source.len(), 340);
        let sample = replay(std::slice::from_ref(&raw), Order::Ascending, &source);
        let s = &sample[0];
        assert_eq!(
            (s.peers.len(), s.matched, s.unequal, s.one_sided),
            (85, 108, 52, 20)
        );
        let batches = exercise(&raw, &source);
        assert_eq!(batches[0].len(), raw.len());
        let results = trial("Test", &batches, &source);
        let first = &results[0];
        assert_eq!(
            (first.matched, first.unequal, first.one_sided),
            (106, 53, 21)
        );
        assert_eq!(s, &results[1]);
    }
}
