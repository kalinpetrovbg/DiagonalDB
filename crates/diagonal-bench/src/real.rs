//! A real shared-nothing executor: one OS thread per lane.
//!
//! Each lane thread only touches its own lane's cells and is reached through a
//! channel, the way a core-per-shard engine or a cluster node would be. Client
//! threads split every operation into lane requests and gather the replies, so
//! the measured numbers include the real cost of fan-out.

use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use diagonal_core::{column_work, place, row_work, Table};

use crate::workload::{percentile, Op};

type Task = Box<dyn FnOnce(&Table, usize) + Send>;

pub struct Executor {
    table: Arc<Table>,
    senders: Vec<Sender<Task>>,
    handles: Vec<JoinHandle<()>>,
}

impl Executor {
    pub fn new(table: Arc<Table>) -> Self {
        let mut senders = Vec::new();
        let mut handles = Vec::new();
        for lane in 0..table.shape().lanes {
            let (tx, rx) = mpsc::channel::<Task>();
            let t = Arc::clone(&table);
            handles.push(thread::spawn(move || {
                for task in rx {
                    task(&t, lane);
                }
            }));
            senders.push(tx);
        }
        Executor {
            table,
            senders,
            handles,
        }
    }

    pub fn read_row(&self, r: usize) -> Vec<u64> {
        let kind = self.table.kind();
        let shape = self.table.shape();
        let (tx, rx) = mpsc::channel();
        for w in row_work(kind, shape, r) {
            let tx = tx.clone();
            self.senders[w.lane]
                .send(Box::new(move |t: &Table, lane| {
                    let mut out = vec![0; t.shape().cols];
                    t.lane_read_row(lane, r, &mut out);
                    let _ = tx.send((lane, out));
                }))
                .expect("lane thread alive");
        }
        drop(tx);
        let mut row = vec![0; shape.cols];
        for (lane, part) in rx {
            for c in 0..shape.cols {
                if place(kind, shape, r, c).lane == lane {
                    row[c] = part[c];
                }
            }
        }
        row
    }

    pub fn sum_column(&self, c: usize) -> u64 {
        let (tx, rx) = mpsc::channel();
        for w in column_work(self.table.kind(), self.table.shape(), c) {
            let tx = tx.clone();
            self.senders[w.lane]
                .send(Box::new(move |t: &Table, lane| {
                    let _ = tx.send(t.lane_sum_column(lane, c));
                }))
                .expect("lane thread alive");
        }
        drop(tx);
        rx.into_iter().fold(0u64, u64::wrapping_add)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.senders.clear();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

pub struct RealResult {
    pub ops_per_sec: f64,
    pub point_p99_us: f64,
    pub scan_p99_us: f64,
    pub checksum: u64,
}

/// Runs `ops` from `clients` concurrent client threads, each with one operation in flight.
pub fn run(exec: &Executor, clients: usize, ops: &[Op]) -> RealResult {
    let start = Instant::now();
    let per_client: Vec<(Vec<f64>, Vec<f64>, u64)> = thread::scope(|s| {
        let handles: Vec<_> = (0..clients)
            .map(|id| {
                s.spawn(move || {
                    let mut points = Vec::new();
                    let mut scans = Vec::new();
                    let mut checksum = 0u64;
                    for op in ops.iter().skip(id).step_by(clients) {
                        let t0 = Instant::now();
                        match *op {
                            Op::Row(r) => {
                                let row = exec.read_row(r);
                                checksum = checksum.wrapping_add(row.iter().fold(0, |a, &x| a ^ x));
                                points.push(t0.elapsed().as_secs_f64() * 1e6);
                            }
                            Op::Scan(c) => {
                                checksum = checksum.wrapping_add(exec.sum_column(c));
                                scans.push(t0.elapsed().as_secs_f64() * 1e6);
                            }
                        }
                    }
                    (points, scans, checksum)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("client thread"))
            .collect()
    });
    let elapsed = start.elapsed().as_secs_f64();
    let mut points: Vec<f64> = per_client
        .iter()
        .flat_map(|p| p.0.iter().copied())
        .collect();
    let mut scans: Vec<f64> = per_client
        .iter()
        .flat_map(|p| p.1.iter().copied())
        .collect();
    RealResult {
        ops_per_sec: ops.len() as f64 / elapsed,
        point_p99_us: percentile(&mut points, 99.0),
        scan_p99_us: percentile(&mut scans, 99.0),
        checksum: per_client.iter().fold(0u64, |a, p| a.wrapping_add(p.2)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diagonal_core::{LayoutKind, Shape};

    #[test]
    fn executor_agrees_with_the_table() {
        let shape = Shape::new(64, 11, 4).unwrap();
        for kind in LayoutKind::ALL {
            let table = Arc::new(Table::build(kind, shape, |r, c| (r * 31 + c * 7) as u64));
            let exec = Executor::new(Arc::clone(&table));
            for r in 0..shape.rows {
                assert_eq!(exec.read_row(r), table.read_row(r), "{kind} row {r}");
            }
            for c in 0..shape.cols {
                assert_eq!(exec.sum_column(c), table.sum_column(c), "{kind} column {c}");
            }
        }
    }
}
