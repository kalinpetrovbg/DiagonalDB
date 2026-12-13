//! Commit stage measurements for the benchmark. The regular commit path
//! specializes the probe to () and never touches a clock or shared counter.

use crate::error::Result;
use crate::wal::Wal;

pub(crate) enum Stage {
    Lanes,
    Append,
    Flush,
    Publish,
    Wait,
}

pub(crate) trait Probe {
    #[inline]
    fn measure<T>(&mut self, _: Stage, action: impl FnOnce() -> T) -> T {
        action()
    }

    #[inline]
    fn commit_log(&mut self, wal: &Wal, end: u64) -> Result<()> {
        self.measure(Stage::Flush, || wal.commit(end, &mut ()))
    }
}

impl Probe for () {}

pub(crate) trait LogProbe {
    #[inline]
    fn wait<T>(&mut self, action: impl FnOnce() -> T) -> T {
        action()
    }

    #[inline]
    fn write<T>(&mut self, action: impl FnOnce() -> T) -> T {
        action()
    }

    #[inline]
    fn sync(
        &mut self,
        _target: u64,
        action: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        action()
    }

    fn covered(&mut self, _end: u64, _synced: u64) {}
}

impl LogProbe for () {}

#[cfg(feature = "bench-internals")]
use std::time::{Duration, Instant};

/// Elapsed time across commits on one worker, including scheduling delays.
#[cfg(feature = "bench-internals")]
#[derive(Default)]
pub struct CommitTimings {
    pub lanes: Duration,
    pub append: Duration,
    pub flush: Duration,
    pub publish: Duration,
    pub wait: Duration,
}

#[cfg(feature = "bench-internals")]
impl Probe for CommitTimings {
    fn measure<T>(&mut self, stage: Stage, action: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let value = action();
        let elapsed = start.elapsed();
        match stage {
            Stage::Lanes => self.lanes += elapsed,
            Stage::Append => self.append += elapsed,
            Stage::Flush => self.flush += elapsed,
            Stage::Publish => self.publish += elapsed,
            Stage::Wait => self.wait += elapsed,
        }
        value
    }
}

/// One successful sync_data call and the last byte boundary in its group.
#[cfg(feature = "bench-internals")]
#[derive(Clone, Copy, Debug)]
pub struct SyncCall {
    pub target: u64,
    pub started: Instant,
    pub finished: Instant,
}

/// One commit's observations, kept private to the calling worker. A follower
/// can wait more than once, then lead the group that covers its record.
#[cfg(feature = "bench-internals")]
#[derive(Default, Debug)]
pub struct SyncTimings {
    pub group_wait: Duration,
    pub write: Duration,
    pub call: Option<SyncCall>,
    pub end: u64,
    pub synced: u64,
}

#[cfg(feature = "bench-internals")]
impl Probe for SyncTimings {
    fn commit_log(&mut self, wal: &Wal, end: u64) -> Result<()> {
        wal.commit(end, self)
    }
}

#[cfg(feature = "bench-internals")]
impl LogProbe for SyncTimings {
    fn wait<T>(&mut self, action: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let value = action();
        self.group_wait += started.elapsed();
        value
    }

    fn write<T>(&mut self, action: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let value = action();
        self.write += started.elapsed();
        value
    }

    fn sync(
        &mut self,
        target: u64,
        action: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let started = Instant::now();
        action()?;
        let finished = Instant::now();
        // A successful leader always covers its own record.
        assert!(self.call.is_none());
        self.call = Some(SyncCall {
            target,
            started,
            finished,
        });
        Ok(())
    }

    fn covered(&mut self, end: u64, synced: u64) {
        self.end = end;
        self.synced = synced;
    }
}
