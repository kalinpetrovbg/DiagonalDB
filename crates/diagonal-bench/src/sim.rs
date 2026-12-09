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
    simulate_with(shape, cost, clients, ops, 0.0, |op| {
        Some(match *op {
            Op::Row(r) => (row_work(kind, shape, r), false),
            Op::Scan(c) => (column_work(kind, shape, c), false),
        })
    })
    .result
}

pub struct PlannedResult {
    pub result: SimResult,
    /// Operations whose data could not be read at all.
    pub unavailable: usize,
    /// Share of operations that had to decode or fall back to another copy.
    pub degraded_fraction: f64,
}

/// Runs `ops` where `plan` decides the lane requests of each operation.
/// A degraded operation pays `decode_us` extra on the client after its lanes reply.
pub fn simulate_with(
    shape: Shape,
    cost: &CostModel,
    clients: usize,
    ops: &[Op],
    decode_us: f64,
    plan: impl Fn(&Op) -> Option<(Vec<LaneWork>, bool)>,
) -> PlannedResult {
    let mut lane_free = vec![0.0f64; shape.lanes];
    let mut lane_busy = vec![0.0f64; shape.lanes];
    // Times are non-negative, so their bit patterns sort like the numbers.
    let mut ready: BinaryHeap<Reverse<(u64, usize)>> = (0..clients)
        .map(|id| Reverse((0f64.to_bits(), id)))
        .collect();
    let mut point_lat = Vec::new();
    let mut scan_lat = Vec::new();
    let mut end = 0.0f64;
    let mut unavailable = 0usize;
    let mut degraded = 0usize;

    for op in ops {
        let Reverse((bits, id)) = ready.pop().expect("at least one client");
        let t = f64::from_bits(bits);
        let Some((work, is_degraded)) = plan(op) else {
            unavailable += 1;
            ready.push(Reverse((bits, id)));
            continue;
        };
        let mut done = t;
        for w in &work {
            let c = cost.cost(w);
            let finish = lane_free[w.lane].max(t) + c;
            lane_free[w.lane] = finish;
            lane_busy[w.lane] += c;
            done = done.max(finish);
        }
        if is_degraded {
            degraded += 1;
            done += decode_us;
        }
        match op {
            Op::Row(_) => point_lat.push(done - t),
            Op::Scan(_) => scan_lat.push(done - t),
        }
        end = end.max(done);
        ready.push(Reverse((done.to_bits(), id)));
    }

    let served = ops.len() - unavailable;
    let mean_busy = lane_busy.iter().sum::<f64>() / shape.lanes as f64;
    let max_busy = lane_busy.iter().cloned().fold(0.0, f64::max);
    PlannedResult {
        result: SimResult {
            ops_per_sec: if end > 0.0 {
                served as f64 / end * 1e6
            } else {
                0.0
            },
            point_p99_us: percentile(&mut point_lat, 99.0),
            scan_p99_us: percentile(&mut scan_lat, 99.0),
            lane_imbalance: if mean_busy > 0.0 {
                max_busy / mean_busy
            } else {
                1.0
            },
        },
        unavailable,
        degraded_fraction: if served > 0 {
            degraded as f64 / served as f64
        } else {
            0.0
        },
    }
}

/// A storage device with internal parallelism, as real NVMe drives have.
///
/// A lane request first pays `request_us` on the lane's serial path (driver,
/// controller). Each of its runs is then one I/O: it occupies one of
/// `queue_depth` parallel flash slots for `io_us`, then transfers its bytes
/// over the lane's serial bus at `byte_us` per byte. With `queue_depth = 1`
/// the drive does one random read at a time.
#[derive(Clone, Copy, Debug)]
pub struct DeviceModel {
    pub request_us: f64,
    pub io_us: f64,
    pub byte_us: f64,
    pub cell_bytes: f64,
    pub queue_depth: usize,
}

struct Device {
    slots: Vec<f64>,
    bus_free: f64,
}

impl Device {
    /// Serves one lane request issued at `t`; returns its completion time.
    fn serve(&mut self, m: &DeviceModel, w: &LaneWork, t: f64) -> f64 {
        let start = self.bus_free.max(t);
        self.bus_free = start + m.request_us;
        let ready = self.bus_free;
        let runs = w.runs.max(1);
        let bytes_per_io = w.cells as f64 * m.cell_bytes / runs as f64;
        let mut done = ready;
        for _ in 0..runs {
            let slot = self
                .slots
                .iter_mut()
                .min_by(|a, b| a.total_cmp(b))
                .expect("queue depth >= 1");
            let flash_done = slot.max(ready) + m.io_us;
            *slot = flash_done;
            let xfer = self.bus_free.max(flash_done);
            self.bus_free = xfer + bytes_per_io * m.byte_us;
            done = done.max(self.bus_free);
        }
        done
    }
}

/// Like [`simulate`], but every lane is a [`DeviceModel`] drive.
pub fn simulate_device(
    kind: LayoutKind,
    shape: Shape,
    model: &DeviceModel,
    clients: usize,
    ops: &[Op],
) -> SimResult {
    let mut devices: Vec<Device> = (0..shape.lanes)
        .map(|_| Device {
            slots: vec![0.0; model.queue_depth.max(1)],
            bus_free: 0.0,
        })
        .collect();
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
        let done = work
            .iter()
            .map(|w| devices[w.lane].serve(model, w, t))
            .fold(t, f64::max);
        match op {
            Op::Row(_) => point_lat.push(done - t),
            Op::Scan(_) => scan_lat.push(done - t),
        }
        end = end.max(done);
        ready.push(Reverse((done.to_bits(), id)));
    }
    SimResult {
        ops_per_sec: ops.len() as f64 / end * 1e6,
        point_p99_us: percentile(&mut point_lat, 99.0),
        scan_p99_us: percentile(&mut scan_lat, 99.0),
        lane_imbalance: f64::NAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRIVE: DeviceModel = DeviceModel {
        request_us: 0.0,
        io_us: 10.0,
        byte_us: 0.0,
        cell_bytes: 0.0,
        queue_depth: 1,
    };

    /// With queue depth 1 a 4-run request takes 4 I/O times; with depth 4 it
    /// takes one, because the drive reads all four at once.
    #[test]
    fn queue_depth_lets_a_drive_read_runs_in_parallel() {
        let w = LaneWork {
            lane: 0,
            cells: 4,
            runs: 4,
        };
        let mut serial = Device {
            slots: vec![0.0; 1],
            bus_free: 0.0,
        };
        let mut parallel = Device {
            slots: vec![0.0; 4],
            bus_free: 0.0,
        };
        assert_eq!(serial.serve(&DRIVE, &w, 0.0), 40.0);
        let deep = DeviceModel {
            queue_depth: 4,
            ..DRIVE
        };
        assert_eq!(parallel.serve(&deep, &w, 0.0), 10.0);
    }

    #[test]
    fn transfers_share_one_bus() {
        let m = DeviceModel {
            request_us: 0.0,
            io_us: 0.0,
            byte_us: 1.0,
            cell_bytes: 1.0,
            queue_depth: 8,
        };
        let mut d = Device {
            slots: vec![0.0; 8],
            bus_free: 0.0,
        };
        let w = LaneWork {
            lane: 0,
            cells: 8,
            runs: 4,
        };
        assert_eq!(d.serve(&m, &w, 0.0), 8.0); // 8 bytes, one at a time
    }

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
