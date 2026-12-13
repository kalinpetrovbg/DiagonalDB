//! Fixed mixed workload for paired matrices. Worker ownership makes the
//! sequence of changes to each pair independent of thread scheduling.
use std::time::Instant;

use diagonal_store::{Durability, Options, Placement, RowId, Store, Tx, Value};

use crate::engine::BenchDir;
use crate::hot::together;
use crate::workload::{percentile, Rng};

const HUBS: usize = 64;
const PEERS: usize = 128;
const FIXED: usize = 6;
type Edit = (usize, usize);

#[derive(Clone, Copy)]
enum Pattern {
    Independent,
    Strided,
    Hot,
}

impl Pattern {
    fn label(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Strided => "strided",
            Self::Hot => "hot",
        }
    }

    fn trace(self, run: usize, writers: usize, pairs: usize) -> Vec<Vec<Edit>> {
        assert!(8_usize.is_multiple_of(writers) && pairs.is_multiple_of(writers));
        (0..writers)
            .map(|w| {
                let mut rng = Rng::new(((run as u64) << 32) | w as u64);
                (0..pairs / writers)
                    .map(|_| {
                        let hub = w * (8 / writers) + rng.below(8 / writers);
                        let peer = w * (16 / writers) + rng.below(16 / writers);
                        match self {
                            Self::Independent => (hub, peer),
                            Self::Strided => (8 * hub, 8 * peer),
                            Self::Hot => (0, peer),
                        }
                    })
                    .collect()
            })
            .collect()
    }
}

// One changed report, two private markers and two diagonal counters.
// The engine masks the marker bit before assigning its physical lane.
fn destinations(p: Placement, lanes: usize, a: RowId, b: RowId) -> [usize; 5] {
    [(a, b), (a, b), (b, a), (a, a), (b, b)].map(|(r, c)| p.lane(lanes, r, c))
}

struct Matrix {
    db: Store,
    hubs: Vec<String>,
    peers: Vec<String>,
}

impl Matrix {
    fn load(dir: &BenchDir, placement: Placement, lanes: usize) -> Self {
        let opts = Options {
            lanes,
            placement,
            durability: Durability::Write,
            ..Options::default()
        };
        let db = Store::open_paired(&dir.0, opts).unwrap();
        let hubs: Vec<_> = (0..HUBS).map(|h| format!("h{h:02}")).collect();
        let peers: Vec<_> = (0..PEERS).map(|p| format!("p{p:03}")).collect();
        for hub in &hubs {
            let mut tx = Tx::new();
            for (p, peer) in peers.iter().enumerate() {
                tx.set(hub, peer, 0)
                    .set(peer, hub, i64::from(p >= PEERS - FIXED));
            }
            db.commit(tx).unwrap();
        }
        db.seal().unwrap();
        Self { db, hubs, peers }
    }

    fn check(&self) {
        for hub in &self.hubs {
            let diffs = self.db.verify_diagonal(hub).unwrap();
            assert_eq!(diffs.len(), FIXED);
            for (d, p) in diffs.iter().zip(&self.peers[PEERS - FIXED..]) {
                assert_eq!(&d.peer, p);
                assert_eq!(d.values.forward, Some(0.into()));
                assert_eq!(d.values.reverse, Some(1.into()));
            }
        }
        for (p, peer) in self.peers.iter().enumerate() {
            let count = if p >= PEERS - FIXED { HUBS } else { 0 };
            assert_eq!(self.db.verify_diagonal(peer).unwrap().len(), count);
        }
    }

    fn lane_share(&self, trace: &[Vec<Edit>]) -> f64 {
        let ids = |names: &[String]| {
            names
                .iter()
                .map(|n| self.db.row_id(n).unwrap())
                .collect::<Vec<_>>()
        };
        let (hubs, peers) = (ids(&self.hubs), ids(&self.peers));
        let lanes = self.db.lanes();
        let mut writes = vec![0; lanes];
        for &(h, p) in trace.iter().flatten() {
            for i in destinations(self.db.placement(), lanes, hubs[h], peers[p]) {
                writes[i] += 2_usize; // introduce a difference, then repair it
            }
        }
        *writes.iter().max().unwrap() as f64 / writes.iter().sum::<usize>() as f64
    }

    fn worker(&self, trace: &[Edit]) -> (Instant, Instant, Vec<f64>, Vec<f64>) {
        let mut commits = Vec::with_capacity(trace.len() * 2);
        let mut reads = Vec::with_capacity(trace.len().div_ceil(4));
        let started = Instant::now();
        for (i, &(h, p)) in trace.iter().enumerate() {
            let (hub, peer) = (&self.hubs[h], &self.peers[p]);
            for value in [1, 0] {
                let start = Instant::now();
                let mut tx = Tx::new();
                tx.set(hub, peer, value);
                self.db.commit(tx).unwrap();
                commits.push(start.elapsed().as_secs_f64() * 1e6);
                if value == 1 && i % 4 == 0 {
                    let start = Instant::now();
                    let diffs = self.db.diagonal(hub).unwrap();
                    reads.push(start.elapsed().as_secs_f64() * 1e6);
                    // A concurrent hot hub can include other workers' edits.
                    let own = diffs.iter().find(|d| d.peer == *peer).unwrap();
                    assert_eq!(own.values.forward, Some(Value::Int(1)));
                    assert_eq!(own.values.reverse, Some(Value::Int(0)));
                }
            }
        }
        (started, Instant::now(), commits, reads)
    }
}

fn measure(
    run: usize,
    pattern: Pattern,
    writers: usize,
    lanes: usize,
    placement: Placement,
    trace: &[Vec<Edit>],
) {
    let dir = BenchDir::new();
    let matrix = Matrix::load(&dir, placement, lanes);
    matrix.check();
    let share = matrix.lane_share(trace);
    let results = together(writers, |w| matrix.worker(&trace[w]));
    let start = results.iter().map(|r| r.0).min().unwrap();
    let stop = results.iter().map(|r| r.1).max().unwrap();
    let (mut commits, mut reads) = (Vec::new(), Vec::new());
    for (_, _, writes, queries) in results {
        commits.extend(writes);
        reads.extend(queries);
    }
    let rate = commits.len() as f64 / (stop - start).as_secs_f64();
    matrix.check();
    let (nw, nr) = (commits.len(), reads.len());
    let (w99, r99) = (percentile(&mut commits, 99.0), percentile(&mut reads, 99.0));
    let name = pattern.label();
    println!("{run},{name},{writers},{lanes},{placement},{nw},{nr},{rate:.1},{w99:.3},{r99:.3},{share:.6}");
}

pub fn run(quick: bool) {
    println!("run,pattern,writers,lanes,placement,commits,reads,commits_per_s,commit_p99_us,read_p99_us,busiest_write_share");
    for run in 1..=if quick { 1 } else { 3 } {
        for pattern in [Pattern::Independent, Pattern::Strided, Pattern::Hot] {
            for writers in [1, 2, 4] {
                let trace = pattern.trace(run, writers, if quick { 128 } else { 4096 });
                for lanes in [7, 8] {
                    let mut placements =
                        [Placement::Diagonal, Placement::PairHash, Placement::ByRow];
                    placements.rotate_left(run - 1);
                    for placement in placements {
                        measure(run, pattern, writers, lanes, placement, &trace);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn workers_own_their_pairs_even_at_a_shared_hub() {
        for pattern in [Pattern::Independent, Pattern::Strided, Pattern::Hot] {
            for n in [1, 2, 4] {
                let trace = pattern.trace(1, n, 512);
                let mut owners = BTreeMap::new();
                assert_eq!(trace.iter().map(Vec::len).sum::<usize>(), 512);
                for (w, edits) in trace.iter().enumerate() {
                    for &(h, p) in edits {
                        assert!(h < HUBS && p < PEERS - FIXED);
                        assert_eq!(*owners.entry((h, p)).or_insert(w), w);
                    }
                }
            }
        }
    }

    #[test]
    fn modeled_lanes_match_physical_cells_after_a_toggle() {
        for placement in [Placement::Diagonal, Placement::PairHash, Placement::ByRow] {
            let dir = BenchDir::new();
            let db = Store::open_paired(
                &dir.0,
                Options {
                    lanes: 7,
                    placement,
                    ..Options::default()
                },
            )
            .unwrap();
            let mut tx = Tx::new();
            tx.set("a", "b", 0).set("b", "a", 0);
            db.commit(tx).unwrap();
            db.seal().unwrap();
            let mut tx = Tx::new();
            tx.set("a", "b", 1);
            db.commit(tx).unwrap();
            let mut expected = [0; 7];
            for i in destinations(
                placement,
                7,
                db.row_id("a").unwrap(),
                db.row_id("b").unwrap(),
            ) {
                expected[i] += 1;
            }
            let actual: Vec<_> = db.stats().lanes.iter().map(|l| l.memtable_cells).collect();
            assert_eq!(actual, expected);
        }
    }
}
