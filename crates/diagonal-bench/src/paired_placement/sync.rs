//! Paired trials with and without the internal log clocks. Attribute time
//! after all workers join, without a shared trace or extra log counters.
use std::fmt;
use std::time::{Duration, Instant};

use diagonal_store::SyncTimings;

use super::{percentile, together, BenchDir, Durability, Matrix, Mode, Pattern, Placement};

pub(super) struct Commit {
    pub start: Instant,
    pub stop: Instant,
    pub log: SyncTimings,
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

#[derive(Default)]
struct Totals {
    elapsed: Duration,
    wait: Duration,
    write: Duration,
    sync: Duration,
    overlap: Duration,
}

impl fmt::Display for Totals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [elapsed, wait, write, sync, overlap] =
            [self.elapsed, self.wait, self.write, self.sync, self.overlap].map(us);
        write!(
            f,
            "{elapsed:.3},{wait:.3},{write:.3},{sync:.3},{overlap:.3}"
        )
    }
}

#[derive(Default)]
struct Profile {
    sizes: [usize; 4],
    calls: usize,
    sync_p50: f64,
    sync_p99: f64,
    all: Totals,
    tail: Totals,
}

fn profile(records: &mut [Commit], writers: usize) -> Profile {
    // The setup seal starts an empty file. No rotations or unrelated
    // appends are allowed inside a trial. Each target ends one whole record.
    let mut calls: Vec<_> = records.iter().filter_map(|r| r.log.call).collect();
    calls.sort_unstable_by_key(|c| c.target);
    records.sort_unstable_by_key(|r| r.log.end);
    assert!(!calls.is_empty() && records[0].log.end > 0);
    assert!(records.windows(2).all(|w| w[0].log.end < w[1].log.end));
    assert!(calls.windows(2).all(|w| w[0].finished <= w[1].started));
    let mut result = Profile::default();
    let mut first = 0;
    for call in &calls {
        let last = records
            .binary_search_by_key(&call.target, |r| r.log.end)
            .unwrap();
        let size = last + 1 - first;
        assert!((1..=writers).contains(&size));
        result.sizes[size - 1] += 1;
        for r in &records[first..=last] {
            // A later leader may have synchronized more by the time a
            // follower wakes. Check both the first covering call and the
            // actual synchronized position observed under the log mutex.
            assert!(
                r.start <= call.started && call.finished <= r.stop,
                "covering synchronization outside commit interval"
            );
            assert!(r.log.synced >= r.log.end, "record was not synchronized");
            let i = calls
                .binary_search_by_key(&r.log.synced, |c| c.target)
                .unwrap();
            assert!(calls[i].finished <= r.stop);
            if let Some(own) = r.log.call {
                assert_eq!(own.target, call.target);
            }
        }
        first = last + 1;
    }
    assert_eq!(first, records.len());
    result.calls = calls.len();
    let mut latencies: Vec<_> = calls.iter().map(|c| us(c.finished - c.started)).collect();
    result.sync_p50 = percentile(&mut latencies, 50.0);
    result.sync_p99 = percentile(&mut latencies, 99.0);

    // Waiting includes other workers' I/O. Intersect each commit with the
    // serialized sync intervals to quantify that overlap without adding it
    // to the three disjoint stages. Keep the slowest 1% of each run too.
    records.sort_unstable_by_key(|r| std::cmp::Reverse(r.stop - r.start));
    let tail_count = records.len().div_ceil(100);
    for (i, r) in records.iter().enumerate() {
        let own = r
            .log
            .call
            .map(|c| c.finished - c.started)
            .unwrap_or_default();
        let from = calls.partition_point(|c| c.finished <= r.start);
        let overlap: Duration = calls[from..]
            .iter()
            .take_while(|c| c.started < r.stop)
            .map(|c| c.finished.min(r.stop) - c.started.max(r.start))
            .sum();
        let elapsed = r.stop - r.start;
        assert!(own <= overlap && overlap <= elapsed);
        assert!(r.log.group_wait + r.log.write + own <= elapsed);
        let add = |total: &mut Totals| {
            total.elapsed += elapsed;
            total.wait += r.log.group_wait;
            total.write += r.log.write;
            total.sync += own;
            total.overlap += overlap;
        };
        add(&mut result.all);
        if i < tail_count {
            add(&mut result.tail);
        }
    }
    result
}

fn trial(matrix: &Matrix, trace: &[Vec<super::Edit>], timed: bool) -> String {
    let writers = trace.len();
    let mode = if timed {
        Mode::SyncProfile
    } else {
        Mode::Mixed
    };
    matrix.check();
    let workers = together(writers, |i| matrix.worker(&trace[i], mode));
    let start = workers.iter().map(|w| w.started).min().unwrap();
    let stop = workers.iter().map(|w| w.stopped).max().unwrap();
    matrix.check();
    let mut commits = Vec::new();
    let mut records = Vec::new();
    let mut reads = 0;
    for worker in workers {
        commits.extend(worker.commits);
        records.extend(worker.sync);
        reads += worker.reads.len();
    }
    let n = commits.len();
    assert_eq!(n, trace.iter().map(Vec::len).sum::<usize>() * 2);
    assert_eq!(reads, n / 8);
    assert_eq!(records.len(), if timed { n } else { 0 });
    let elapsed = us(stop - start);
    let p50 = percentile(&mut commits, 50.0);
    let p99 = percentile(&mut commits, 99.0);
    let Profile {
        sizes: [g1, g2, g3, g4],
        calls,
        sync_p50,
        sync_p99,
        all,
        tail,
    } = if timed {
        profile(&mut records, writers)
    } else {
        Profile::default()
    };
    format!("{writers},{timed},{n},{reads},{elapsed:.3},{p50:.3},{p99:.3},{g1},{g2},{g3},{g4},{calls},{sync_p50:.3},{sync_p99:.3},{all},{tail}")
}

fn header() {
    println!(concat!(
        "seed,pattern,writers,timed,commits,reads,elapsed_us,commit_p50_us,commit_p99_us,",
        "groups_1,groups_2,groups_3,groups_4,sync_calls,sync_p50_us,sync_p99_us,",
        "total_us,wait_us,write_us,sync_us,overlap_us,",
        "tail_total_us,tail_wait_us,tail_write_us,tail_sync_us,tail_overlap_us"
    ));
}

pub(crate) fn run_case(args: &[String]) -> Result<(), &'static str> {
    let quick = args.last().is_some_and(|s| s == "--quick");
    let usage = "expected SEED independent|strided|hot 1|4 control|profile [--quick]";
    if args.len() != 4 + usize::from(quick) {
        return Err(usage);
    }
    let seed: u32 = args[0].parse().map_err(|_| usage)?;
    let pattern = match args[1].as_str() {
        "independent" => Pattern::Independent,
        "strided" => Pattern::Strided,
        "hot" => Pattern::Hot,
        _ => return Err(usage),
    };
    let writers = match args[2].as_str() {
        "1" => 1,
        "4" => 4,
        _ => return Err(usage),
    };
    let timed = match args[3].as_str() {
        "control" => false,
        "profile" => true,
        _ => return Err(usage),
    };
    let trace = pattern.trace(seed as usize, writers, if quick { 32 } else { 512 });
    let dir = BenchDir::new();
    let matrix = Matrix::load_with(&dir, Placement::Diagonal, 8, Durability::Sync);
    header();
    println!(
        "{seed},{},{}",
        pattern.label(),
        trial(&matrix, &trace, timed)
    );
    Ok(())
}

pub(crate) fn run(quick: bool) {
    header();
    for seed in 201..=if quick { 201 } else { 204 } {
        for (i, pattern) in [Pattern::Independent, Pattern::Strided, Pattern::Hot]
            .into_iter()
            .enumerate()
        {
            for writers in [1, 4] {
                let trace = pattern.trace(seed, writers, if quick { 32 } else { 512 });
                let first = (seed + i + writers).is_multiple_of(2);
                for timed in [first, !first] {
                    let dir = BenchDir::new();
                    let matrix = Matrix::load_with(&dir, Placement::Diagonal, 8, Durability::Sync);
                    let row = trial(&matrix, &trace, timed);
                    println!("{seed},{},{row}", pattern.label());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diagonal_store::SyncCall;

    // Two groups. The follower from the first group wakes after the second
    // sync. The next leader spends part of its commit waiting for the first.
    fn example() -> [Commit; 3] {
        let origin = Instant::now();
        let at = |t| origin + Duration::from_micros(t);
        let call = |target, start, stop| {
            Some(SyncCall {
                target,
                started: at(start),
                finished: at(stop),
            })
        };
        let record = |start, stop, end, synced, wait, call| Commit {
            start: at(start),
            stop: at(stop),
            log: SyncTimings {
                end,
                synced,
                call,
                group_wait: Duration::from_micros(wait),
                ..SyncTimings::default()
            },
        };
        [
            record(6, 21, 30, 30, 3, call(30, 12, 20)),
            record(0, 12, 10, 20, 0, call(20, 2, 10)),
            record(1, 23, 20, 30, 20, None),
        ]
    }

    #[test]
    fn account_for_shared_calls_and_partial_overlap_in_log_order() {
        let p = profile(&mut example(), 3);
        assert_eq!(p.sizes, [1, 1, 0, 0]);
        assert_eq!(p.calls, 2);
        assert_eq!(p.all.elapsed.as_micros(), 49);
        assert_eq!(p.all.sync.as_micros(), 16);
        assert_eq!(p.all.wait.as_micros(), 23);
        assert_eq!(p.all.overlap.as_micros(), 36);
        assert_eq!(p.tail.elapsed.as_micros(), 22);
        assert_eq!(p.tail.overlap.as_micros(), 16);
    }

    #[test]
    #[should_panic(expected = "record was not synchronized")]
    fn reject_a_short_synchronized_prefix() {
        let mut records = example();
        records[2].log.synced = 10;
        profile(&mut records, 3);
    }

    #[test]
    #[should_panic(expected = "covering synchronization outside commit interval")]
    fn reject_a_follower_that_returned_early() {
        let mut records = example();
        records[2].stop = records[1].stop - Duration::from_micros(3);
        profile(&mut records, 3);
    }
}
