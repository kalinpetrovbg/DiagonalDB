//! Fixed mixed workload for paired matrices. Worker ownership makes the
//! sequence of changes to each pair independent of thread scheduling.
use std::time::Instant;

use diagonal_store::{CommitTimings, Durability, Options, Placement, RowId, Store, Tx, Value};

use crate::engine::BenchDir;
use crate::hot::together;
use crate::workload::{percentile, Rng};

pub(crate) mod pressure;
pub(crate) mod sync;

const HUBS: usize = 64;
const PEERS: usize = 128;
const FIXED: usize = 6;
type Edit = (usize, usize);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Original,
    Writes,
    Mixed,
    TimedWrites,
    TimedMixed,
    SyncProfile,
}

impl Mode {
    fn timed(self) -> bool {
        matches!(self, Self::TimedWrites | Self::TimedMixed)
    }

    fn reads(self) -> bool {
        !matches!(self, Self::Writes | Self::TimedWrites)
    }
}

struct Samples {
    started: Instant,
    stopped: Instant,
    commits: Vec<f64>,
    reads: Vec<f64>,
    timings: CommitTimings,
    sync: Vec<sync::Commit>,
}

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
        Self::load_with(dir, placement, lanes, Durability::Write)
    }

    fn load_with(
        dir: &BenchDir,
        placement: Placement,
        lanes: usize,
        durability: Durability,
    ) -> Self {
        let opts = Options {
            lanes,
            placement,
            durability,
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

    fn worker(&self, trace: &[Edit], mode: Mode) -> Samples {
        let mut commits = Vec::with_capacity(trace.len() * 2);
        let mut reads = Vec::with_capacity(trace.len().div_ceil(4));
        let mut timings = CommitTimings::default();
        let mut sync = Vec::new();
        if mode == Mode::SyncProfile {
            sync.reserve(trace.len() * 2);
        }
        let started = Instant::now();
        for (i, &(h, p)) in trace.iter().enumerate() {
            let (hub, peer) = (&self.hubs[h], &self.peers[p]);
            for value in [1, 0] {
                let start = Instant::now();
                let mut tx = Tx::new();
                tx.set(hub, peer, value);
                if mode == Mode::SyncProfile {
                    let log = self.db.benchmark_sync_commit(tx).unwrap();
                    let stop = Instant::now();
                    commits.push((stop - start).as_secs_f64() * 1e6);
                    sync.push(sync::Commit { start, stop, log });
                } else {
                    if mode.timed() {
                        self.db.benchmark_commit(tx, &mut timings).unwrap();
                    } else {
                        self.db.commit(tx).unwrap();
                    }
                    commits.push(start.elapsed().as_secs_f64() * 1e6);
                }
                if mode.reads() && value == 1 && i % 4 == 0 {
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
        Samples {
            started,
            stopped: Instant::now(),
            commits,
            reads,
            timings,
            sync,
        }
    }
}

fn measure(
    run: usize,
    pattern: Pattern,
    writers: usize,
    lanes: usize,
    placement: Placement,
    trace: &[Vec<Edit>],
    mode: Mode,
) {
    let dir = BenchDir::new();
    let matrix = Matrix::load(&dir, placement, lanes);
    matrix.check();
    let share = matrix.lane_share(trace);
    let results = together(writers, |w| matrix.worker(&trace[w], mode));
    let start = results.iter().map(|r| r.started).min().unwrap();
    let stop = results.iter().map(|r| r.stopped).max().unwrap();
    let (mut commits, mut reads) = (Vec::new(), Vec::new());
    let mut totals = [0.0; 5];
    for r in results {
        commits.extend(r.commits);
        reads.extend(r.reads);
        let t = r.timings;
        for (total, duration) in totals
            .iter_mut()
            .zip([t.lanes, t.append, t.flush, t.publish, t.wait])
        {
            *total += duration.as_secs_f64() * 1e6;
        }
    }
    let rate = commits.len() as f64 / (stop - start).as_secs_f64();
    matrix.check();
    let (nw, nr) = (commits.len(), reads.len());
    let (w99, r99) = (percentile(&mut commits, 99.0), percentile(&mut reads, 99.0));
    let name = pattern.label();
    if mode == Mode::Original {
        println!("{run},{name},{writers},{lanes},{placement},{nw},{nr},{rate:.1},{w99:.3},{r99:.3},{share:.6}");
        return;
    }
    let timed = mode.timed();
    let read = if nr == 0 {
        String::new()
    } else {
        format!("{r99:.3}")
    };
    let sum = commits.iter().sum::<f64>();
    assert!(totals.iter().sum::<f64>() <= sum + 1e-6);
    let mean = sum / nw as f64;
    let [locks, append, flush, publish, wait] = totals.map(|v| v / nw as f64);
    println!("{run},{name},{writers},{lanes},{placement},{nw},{nr},{timed},{rate:.1},{w99:.3},{read},{mean:.4},{locks:.4},{append:.4},{flush:.4},{publish:.4},{wait:.4}");
}

pub fn run(quick: bool, contention: bool) {
    if contention {
        println!("run,pattern,writers,lanes,placement,commits,reads,timed,commits_per_s,commit_p99_us,read_p99_us,commit_mean_us,lanes_us,append_us,flush_us,publish_us,wait_us");
    } else {
        println!("run,pattern,writers,lanes,placement,commits,reads,commits_per_s,commit_p99_us,read_p99_us,busiest_write_share");
    }
    for run in 1..=if quick { 1 } else { 3 } {
        for pattern in [Pattern::Independent, Pattern::Strided, Pattern::Hot] {
            for writers in [1, 2, 4] {
                let trace = pattern.trace(run, writers, if quick { 128 } else { 4096 });
                for lanes in [7, 8] {
                    let mut placements =
                        [Placement::Diagonal, Placement::PairHash, Placement::ByRow];
                    placements.rotate_left(run - 1);
                    for placement in placements {
                        if contention {
                            let mut modes = [
                                Mode::Writes,
                                Mode::Mixed,
                                Mode::TimedWrites,
                                Mode::TimedMixed,
                            ];
                            modes.rotate_left(run - 1);
                            for mode in modes {
                                measure(run, pattern, writers, lanes, placement, &trace, mode);
                            }
                        } else {
                            measure(
                                run,
                                pattern,
                                writers,
                                lanes,
                                placement,
                                &trace,
                                Mode::Original,
                            );
                        }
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
    use std::fs;

    #[test]
    fn profiling_and_reads_preserve_the_single_writer_log() {
        let trace = Pattern::Strided.trace(2, 1, 32);
        let replay = |mode: Mode, durability| {
            let dir = BenchDir::new();
            let matrix = Matrix::load_with(&dir, Placement::Diagonal, 8, durability);
            let samples = matrix.worker(&trace[0], mode);
            assert_eq!(samples.commits.len(), 64);
            assert_eq!(samples.reads.len(), if mode.reads() { 8 } else { 0 });
            matrix.check();
            drop(matrix);
            let records: BTreeMap<_, _> = fs::read_dir(&dir.0)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "log"))
                .map(|p| (p.file_name().unwrap().to_owned(), fs::read(p).unwrap()))
                .collect();
            assert!(records.values().any(|bytes| !bytes.is_empty()));
            records
        };
        let reference = replay(Mode::Original, Durability::Write);
        for mode in [
            Mode::Writes,
            Mode::Mixed,
            Mode::TimedWrites,
            Mode::TimedMixed,
        ] {
            assert_eq!(replay(mode, Durability::Write), reference);
        }
        assert_eq!(replay(Mode::Mixed, Durability::Sync), reference);
        assert_eq!(replay(Mode::SyncProfile, Durability::Sync), reference);
    }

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
