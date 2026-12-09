//! Deterministic random workloads, shared by the simulator and the real executor.

use diagonal_core::Shape;

/// A logical operation on the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Read every column of one row (OLTP point lookup: "everything about entity r").
    Row(usize),
    /// Aggregate one whole column (OLAP scan: `SELECT sum(c) FROM t`).
    Scan(usize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Workload {
    /// Point reads, keys chosen uniformly.
    PointUniform,
    /// Point reads, keys chosen with a Zipf distribution (YCSB-style hot keys).
    PointZipf,
    /// Column scans, columns chosen uniformly.
    ScanUniform,
    /// Column scans that keep hitting the same column (one dashboard metric).
    ScanHot,
    /// HTAP mix: Zipf point reads plus a fraction of uniform column scans.
    Mixed { scan_fraction: f64 },
}

impl Workload {
    pub fn name(&self) -> String {
        match self {
            Workload::PointUniform => "point reads, uniform".into(),
            Workload::PointZipf => "point reads, zipf 0.99".into(),
            Workload::ScanUniform => "column scans, uniform".into(),
            Workload::ScanHot => "column scans, one hot column".into(),
            Workload::Mixed { scan_fraction } => {
                format!("mixed: zipf points + {:.1}% scans", scan_fraction * 100.0)
            }
        }
    }
}

/// SplitMix64: small, fast, reproducible.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        ((self.next_u64() as u128 * n as u128) >> 64) as usize
    }

    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Zipf sampler over ranks `0..n` with exponent `s`.
pub struct Zipf {
    cdf: Vec<f64>,
}

impl Zipf {
    pub fn new(n: usize, s: f64) -> Self {
        let mut cdf = Vec::with_capacity(n);
        let mut acc = 0.0;
        for k in 1..=n {
            acc += 1.0 / (k as f64).powf(s);
            cdf.push(acc);
        }
        for x in &mut cdf {
            *x /= acc;
        }
        Zipf { cdf }
    }

    pub fn sample(&self, rng: &mut Rng) -> usize {
        let u = rng.unit();
        self.cdf.partition_point(|&p| p < u).min(self.cdf.len() - 1)
    }
}

/// Maps a popularity rank to a row so hot keys are scattered, not clustered at row 0.
/// `rows` must be a power of two (odd multiplier = bijection modulo 2^k).
fn scatter(rank: usize, rows: usize) -> usize {
    debug_assert!(rows.is_power_of_two());
    (rank as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize & (rows - 1)
}

pub fn generate(workload: Workload, shape: Shape, count: usize, seed: u64) -> Vec<Op> {
    assert!(
        shape.rows.is_power_of_two(),
        "workloads need a power-of-two row count"
    );
    let mut rng = Rng::new(seed);
    let zipf = matches!(workload, Workload::PointZipf | Workload::Mixed { .. })
        .then(|| Zipf::new(shape.rows, 0.99));
    let zipf_row = |rng: &mut Rng| scatter(zipf.as_ref().unwrap().sample(rng), shape.rows);
    (0..count)
        .map(|_| match workload {
            Workload::PointUniform => Op::Row(rng.below(shape.rows)),
            Workload::PointZipf => Op::Row(zipf_row(&mut rng)),
            Workload::ScanUniform => Op::Scan(rng.below(shape.cols)),
            Workload::ScanHot => Op::Scan(0),
            Workload::Mixed { scan_fraction } => {
                if rng.unit() < scan_fraction {
                    Op::Scan(rng.below(shape.cols))
                } else {
                    Op::Row(zipf_row(&mut rng))
                }
            }
        })
        .collect()
}

/// `p`-th percentile (0..=100) of a sample, by nearest rank.
pub fn percentile(xs: &mut [f64], p: f64) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let idx = ((p / 100.0) * (xs.len() - 1) as f64).round() as usize;
    xs[idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scatter_is_a_permutation() {
        let rows = 1 << 10;
        let mut seen = vec![false; rows];
        for rank in 0..rows {
            let r = scatter(rank, rows);
            assert!(!seen[r]);
            seen[r] = true;
        }
    }

    #[test]
    fn zipf_prefers_low_ranks() {
        let z = Zipf::new(1000, 0.99);
        let mut rng = Rng::new(1);
        let hits = (0..10_000).filter(|_| z.sample(&mut rng) == 0).count();
        // P(rank 0) = 1 / H(1000, 0.99) ~ 0.13
        assert!((1000..1700).contains(&hits), "{hits}");
    }
}
