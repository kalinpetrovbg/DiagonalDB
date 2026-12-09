//! One executor thread per lane.
//!
//! Every lane has a thread of its own that runs the work sent to that lane:
//! column scans, aggregates, vector search, and building tiles when the
//! store seals or compacts. A lane is then a unit of parallelism, as in the
//! Phase 0 executor: a query over a column runs on every lane at once, and
//! concurrent queries queue per lane instead of each spawning threads.
//!
//! Point operations (`get`, `row`, `commit`) run on the caller's thread and
//! only take the lane's lock; sending them to an executor would add a
//! thread wake-up to an operation that takes microseconds.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use crate::error::Result;
use crate::lane::Lane;

type Job = Box<dyn FnOnce(&RwLock<Lane>) + Send>;

pub struct Executors {
    senders: Vec<Sender<Job>>,
    handles: Vec<JoinHandle<()>>,
}

impl Executors {
    pub fn start(lanes: &Arc<[RwLock<Lane>]>) -> Result<Executors> {
        let mut senders = Vec::with_capacity(lanes.len());
        let mut handles = Vec::with_capacity(lanes.len());
        for i in 0..lanes.len() {
            let (tx, rx) = channel::<Job>();
            let lanes = Arc::clone(lanes);
            let handle = thread::Builder::new()
                .name(format!("diagonaldb-lane-{i}"))
                .spawn(move || {
                    for job in rx {
                        // A panicking job drops its result sender; the caller
                        // sees that and panics in its own thread. The lane's
                        // executor keeps serving.
                        let _ = catch_unwind(AssertUnwindSafe(|| job(&lanes[i])));
                    }
                })?;
            senders.push(tx);
            handles.push(handle);
        }
        Ok(Executors { senders, handles })
    }

    /// Runs `f(lane number, lane)` on every lane's executor at once and
    /// returns the results in lane order.
    pub fn run<T, F>(&self, f: F) -> Vec<T>
    where
        T: Send + 'static,
        F: Fn(usize, &RwLock<Lane>) -> T + Send + Sync + 'static,
    {
        let f = Arc::new(f);
        let (tx, rx) = channel();
        for (i, s) in self.senders.iter().enumerate() {
            let f = Arc::clone(&f);
            let tx = tx.clone();
            s.send(Box::new(move |lane| {
                let _ = tx.send((i, f(i, lane)));
            }))
            .expect("lane executor stopped");
        }
        drop(tx);
        let mut out: Vec<Option<T>> = (0..self.senders.len()).map(|_| None).collect();
        for _ in 0..self.senders.len() {
            let (i, v) = rx.recv().expect("a lane job panicked");
            out[i] = Some(v);
        }
        out.into_iter()
            .map(|v| v.expect("one result per lane"))
            .collect()
    }
}

impl Drop for Executors {
    fn drop(&mut self) {
        self.senders.clear();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}
