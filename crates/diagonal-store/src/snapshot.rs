//! Commit timestamps and reader snapshots.
//!
//! A commit's timestamp is the number of its log record, taken while it
//! holds its lanes, so two transactions that write the same cell get
//! timestamps in the order they apply. Commits finish out of order;
//! `visible` is the newest timestamp below which every commit has
//! finished, and it is what a new reader reads at.
//!
//! Every read registers its snapshot, so that the versions it may still
//! need are kept. The registry is split into stripes on separate cache
//! lines, and a thread always uses the same stripe; each stripe publishes
//! its oldest snapshot in an atomic, so a writer finds the horizon without
//! taking a lock.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::lane::Ts;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An atomic on a cache line of its own.
#[repr(align(128))]
struct Padded(AtomicU64);

impl std::ops::Deref for Padded {
    type Target = AtomicU64;
    fn deref(&self) -> &AtomicU64 {
        &self.0
    }
}

/// How many commits may be between `visible` and the newest timestamp.
const RING: u64 = 256;

/// Which commits have ended, without a lock. Timestamps are given out
/// elsewhere (they are log record numbers: 1, 2, 3, …); a ring of slots
/// records the commits that have ended, and `visible` moves forward over
/// them, pushed by whichever commit ends last.
pub struct Clock {
    visible: Padded,
    /// `done[ts % RING] == ts` once the commit `ts` has ended. Each slot
    /// has a cache line of its own: consecutive commits end on different
    /// threads.
    done: Box<[Padded]>,
}

impl Clock {
    /// A clock whose first commit is timestamp 1; recovered cells have 0.
    pub fn new() -> Clock {
        Clock {
            visible: Padded(AtomicU64::new(0)),
            done: (0..RING).map(|_| Padded(AtomicU64::new(0))).collect(),
        }
    }

    /// The commit `ts` has applied everywhere.
    pub fn end(&self, ts: Ts) {
        // The slot is free once the commit RING before has become visible.
        while ts >= self.visible() + RING {
            std::thread::yield_now();
        }
        self.done[(ts % RING) as usize].store(ts, Ordering::SeqCst);
        loop {
            let v = self.visible.load(Ordering::SeqCst);
            let n = v + 1;
            if self.done[(n % RING) as usize].load(Ordering::SeqCst) != n {
                return;
            }
            let _ = self
                .visible
                .compare_exchange(v, n, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    pub fn visible(&self) -> Ts {
        self.visible.load(Ordering::SeqCst)
    }

    /// Waits until `ts` is visible: until every older commit has applied
    /// too, which takes no longer than those commits hold their lanes.
    pub fn wait(&self, ts: Ts) {
        let mut spins = 0u32;
        while self.visible() < ts {
            if spins < 64 {
                std::hint::spin_loop();
                spins += 1;
            } else {
                std::thread::yield_now();
            }
        }
    }
}

const NONE: Ts = Ts::MAX;

#[repr(align(128))]
struct Stripe {
    snaps: Mutex<Vec<Ts>>,
    /// The oldest snapshot of the stripe, `NONE` if it has none, 0 while
    /// one is being taken.
    oldest: AtomicU64,
}

pub struct Readers {
    stripes: Vec<Stripe>,
}

static NEXT_THREAD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static THREAD: usize = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
}

/// A registered snapshot; dropping it unregisters.
pub struct Snapshot<'a> {
    readers: &'a Readers,
    stripe: usize,
    pub ts: Ts,
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        let s = &self.readers.stripes[self.stripe];
        let mut v = lock(&s.snaps);
        if let Some(i) = v.iter().position(|&t| t == self.ts) {
            v.swap_remove(i);
        }
        s.oldest
            .store(v.iter().copied().min().unwrap_or(NONE), Ordering::SeqCst);
    }
}

impl Readers {
    pub fn new(stripes: usize) -> Readers {
        Readers {
            stripes: (0..stripes.max(1))
                .map(|_| Stripe {
                    snaps: Mutex::new(Vec::new()),
                    oldest: AtomicU64::new(NONE),
                })
                .collect(),
        }
    }

    /// Registers a snapshot at the clock's visible timestamp.
    pub fn enter(&self, clock: &Clock) -> Snapshot<'_> {
        let stripe = THREAD.with(|t| *t) % self.stripes.len();
        let s = &self.stripes[stripe];
        let mut v = lock(&s.snaps);
        // Hold the horizon at 0 while the timestamp is read: a writer that
        // loads `oldest` before this store loaded `visible` before the
        // reader does, so its horizon is no newer than the snapshot.
        s.oldest.store(0, Ordering::SeqCst);
        let ts = clock.visible();
        v.push(ts);
        s.oldest
            .store(v.iter().copied().min().unwrap_or(NONE), Ordering::SeqCst);
        Snapshot {
            readers: self,
            stripe,
            ts,
        }
    }

    /// A timestamp that no registered or future snapshot is older than:
    /// versions older than the newest one at or before it can go.
    pub fn horizon(&self, clock: &Clock) -> Ts {
        let visible = clock.visible();
        self.stripes
            .iter()
            .map(|s| s.oldest.load(Ordering::SeqCst))
            .fold(visible, Ts::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn visible_waits_for_every_older_commit() {
        let c = Clock::new();
        c.end(2);
        assert_eq!(c.visible(), 0);
        c.end(1);
        assert_eq!(c.visible(), 2);
        c.end(3);
        assert_eq!(c.visible(), 3);
        c.wait(3);
    }

    #[test]
    fn visible_is_exact_under_threads() {
        let c = Clock::new();
        let next = AtomicU64::new(1);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..20_000 {
                        let t = next.fetch_add(1, Ordering::SeqCst);
                        c.end(t);
                        c.wait(t);
                    }
                });
            }
        });
        assert_eq!(c.visible(), 80_000);
    }

    #[test]
    fn snapshots_hold_the_horizon() {
        let c = Clock::new();
        let r = Readers::new(4);
        c.end(1);
        let s = r.enter(&c);
        assert_eq!(s.ts, 1);
        c.end(2);
        assert_eq!(r.horizon(&c), 1);
        drop(s);
        assert_eq!(r.horizon(&c), 2);
    }
}
