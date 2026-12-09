//! Closed-loop lane simulator.
//!
//! Each lane is an independent server with a FIFO queue. A logical operation
//! is split into per-lane requests (from `row_work` / `column_work`); it
//! completes when the slowest of its requests completes. `clients` callers
//! each keep one operation in flight. The cost of a request is
//! `request + runs * run + bytes * byte` microseconds, so the same layouts can
//! be judged on cores, on NVMe drives or on cluster nodes.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use diagonal_core::{column_work, row_work, LaneWork, LayoutKind, Shape};

use crate::workload::{percentile, Op};

#[derive(Clone, Copy, Debug)]
pub struct CostModel {
    pub name: &'static str,
    /// Fixed cost of one request to a lane (dispatch, RPC, syscall).
    pub request_us: f64,
    /// Cost of starting one contiguous run (cache miss, random I/O).
    pub run_us: f64,
    /// Transfer cost per byte.
    pub byte_us: f64,
    /// Size of one cell.
    pub cell_bytes: f64,
}

impl CostModel {
    pub fn cost(&self, w: &LaneWork) -> f64 {
        self.request_us
            + w.runs as f64 * self.run_us
            + w.cells as f64 * self.cell_bytes * self.byte_us
    }
}

pub struct SimResult {
    pub ops_per_sec: f64,
    pub point_p99_us: f64,
    pub scan_p99_us: f64,
    /// Busiest lane's work divided by the average lane's work (1.0 = perfectly even).
    pub lane_imbalance: f64,
}

pub fn simulate(
    kind: LayoutKind,
    shape: Shape,
    cost: &CostModel,
    clients: usize,
    ops: &[Op],
) -> SimResult {
    let mut lane_free = vec![0.0f64; shape.lanes];
    let mut lane_busy = vec![0.0f64; shape.lanes];
    // Times are non-negative, so their bit patterns sort like the numbers.
    let mut ready: BinaryHeap<Reverse<(u64, usize)>> = (0..clients)
        .map(|id| Reverse((0f64.to_bits(), id)))
        .collect();
    let mut point_lat = Vec::new();
    let mut scan_lat = Vec::new();
    let mut end = 0.0f64;

    for op in ops {
        let Reverse((bits, id)) = ready.pop().expect("at least one client");
        let t = f64::from_bits(bits);
        let work = match *op {
            Op::Row(r) => row_work(kind, shape, r),
            Op::Scan(c) => column_work(kind, shape, c),
        };
        let mut done = t;
        for w in &work {
            let c = cost.cost(w);
            let finish = lane_free[w.lane].max(t) + c;
            lane_free[w.lane] = finish;
            lane_busy[w.lane] += c;
            done = done.max(finish);
        }
        match op {
            Op::Row(_) => point_lat.push(done - t),
            Op::Scan(_) => scan_lat.push(done - t),
        }
        end = end.max(done);
        ready.push(Reverse((done.to_bits(), id)));
    }

    let mean_busy = lane_busy.iter().sum::<f64>() / shape.lanes as f64;
    let max_busy = lane_busy.iter().cloned().fold(0.0, f64::max);
    SimResult {
        ops_per_sec: ops.len() as f64 / end * 1e6,
        point_p99_us: percentile(&mut point_lat, 99.0),
        scan_p99_us: percentile(&mut scan_lat, 99.0),
        lane_imbalance: if mean_busy > 0.0 {
            max_busy / mean_busy
        } else {
            1.0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: CostModel = CostModel {
        name: "unit",
        request_us: 1.0,
        run_us: 0.0,
        byte_us: 0.0,
        cell_bytes: 0.0,
    };

    #[test]
    fn single_client_latency_is_the_slowest_lane() {
        let shape = Shape::new(16, 4, 4).unwrap();
        let r = simulate(LayoutKind::Diagonal, shape, &UNIT, 1, &[Op::Row(0)]);
        assert_eq!(r.point_p99_us, 1.0); // four lanes in parallel, one request each
    }

    #[test]
    fn hot_column_saturates_one_lane_in_column_per_lane() {
        let shape = Shape::new(16, 4, 4).unwrap();
        let ops = vec![Op::Scan(0); 100];
        let per_lane = simulate(LayoutKind::ColumnPerLane, shape, &UNIT, 8, &ops);
        let diagonal = simulate(LayoutKind::Diagonal, shape, &UNIT, 8, &ops);
        assert!((per_lane.lane_imbalance - 4.0).abs() < 1e-9);
        assert!((diagonal.lane_imbalance - 1.0).abs() < 1e-9);
    }
}
