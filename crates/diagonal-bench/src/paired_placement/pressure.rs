//! One trial in an isolated Linux cgroup. The driver pins this process
//! before it creates any worker, then alternates binaries on the same CPUs.
use std::fs;
use std::time::Instant;

use super::{percentile, together, BenchDir, Durability, Matrix, Mode, Pattern, Placement};

const WRITERS: usize = 4;
const LANES: usize = 8;
const USAGE: &str = "expected SEED independent|strided|hot write|sync [--quick]";

fn usage_us(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))?
        .trim()
        .parse()
        .ok()
}

fn cpu_us() -> Result<u64, String> {
    let path = "/sys/fs/cgroup/cpu.stat";
    let stat = fs::read_to_string(path)
        .map_err(|e| format!("requires an isolated Linux cgroup v2 ({path}: {e})"))?;
    usage_us(&stat).ok_or_else(|| format!("missing usage_usec in {path}"))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let quick = args.last().is_some_and(|s| s == "--quick");
    if args.len() != 3 + usize::from(quick) {
        return Err(USAGE.into());
    }
    let seed: u32 = args[0].parse().map_err(|_| USAGE)?;
    let pattern = match args[1].as_str() {
        "independent" => Pattern::Independent,
        "strided" => Pattern::Strided,
        "hot" => Pattern::Hot,
        _ => return Err(USAGE.into()),
    };
    let durability = match args[2].as_str() {
        "write" => Durability::Write,
        "sync" => Durability::Sync,
        _ => return Err(USAGE.into()),
    };
    let cpus = std::thread::available_parallelism().map_err(|e| e.to_string())?;
    let dir = BenchDir::new();
    let matrix = Matrix::load_with(&dir, Placement::Diagonal, LANES, durability);
    // Keep a quarter of every writer's trace for the disk-synchronized
    // group. Each worker has its own RNG, independent of trace length.
    let cycles = match (quick, durability) {
        (true, _) => 128,
        (false, Durability::Sync) => 512,
        _ => 2048,
    };
    let trace = pattern.trace(seed as usize, WRITERS, cycles);
    // Record a stable checksum of the ordered edits, independent of scheduling.
    let checksum = trace.iter().flatten().fold(0_u64, |sum, &(h, p)| {
        sum.wrapping_mul(65537)
            .wrapping_add((h * super::PEERS + p) as u64)
    });
    matrix.check();

    // Include worker creation, the barrier and joins in both intervals.
    // The setup, endpoint checks and percentile calculations stay outside.
    let before = cpu_us()?;
    let start = Instant::now();
    let samples = together(WRITERS, |i| matrix.worker(&trace[i], Mode::Mixed));
    let elapsed = start.elapsed().as_micros();
    let cpu = cpu_us()?
        .checked_sub(before)
        .filter(|v| *v > 0)
        .ok_or("cgroup CPU time did not advance")?;
    matrix.check();

    let mut commits = Vec::new();
    let mut reads = Vec::new();
    for sample in samples {
        commits.extend(sample.commits);
        reads.extend(sample.reads);
    }
    let (nw, nr) = (commits.len(), reads.len());
    assert_eq!((nw, nr), (cycles * 2, cycles / 4));
    let write = percentile(&mut commits, 99.0);
    let read = percentile(&mut reads, 99.0);
    let name = pattern.label();
    let mode = &args[2];
    println!("{seed},{name},{mode},{cpus},{WRITERS},{LANES},{checksum:016x},{nw},{nr},{elapsed},{cpu},{write:.3},{read:.3}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_uses_the_same_prefix_for_each_worker() {
        for pattern in [Pattern::Independent, Pattern::Strided, Pattern::Hot] {
            let long = pattern.trace(101, WRITERS, 2048);
            let short = pattern.trace(101, WRITERS, 512);
            for (edits, prefix) in long.iter().zip(short) {
                assert_eq!(prefix.len(), 128);
                assert!(edits.starts_with(&prefix));
            }
        }
    }

    #[test]
    fn cpu_accounting_requires_the_total_in_microseconds() {
        assert_eq!(
            usage_us("user_usec 10\nusage_usec 13\nsystem_usec 3"),
            Some(13)
        );
        for text in [
            "usage_nsec 22",
            "user_usec 10",
            "usage_usec -1",
            "throttled_usec 8",
        ] {
            assert_eq!(usage_us(text), None);
        }
    }

    #[test]
    fn reject_invalid_inputs_before_opening_a_store() {
        for args in [
            "",
            "101 none sync",
            "101 hot buffer",
            "1 strided sync --other",
            "-1 hot write",
        ] {
            let args = args
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert!(run(&args).is_err());
        }
    }
}
