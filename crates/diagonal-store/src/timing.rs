//! Commit stage measurements for the benchmark. The regular commit path
//! specializes the probe to () and never touches a clock or shared counter.

pub(crate) enum Stage {
    Lanes,
    Append,
    Flush,
    Publish,
    Wait,
}

pub(crate) trait Probe {
    fn measure<T>(&mut self, stage: Stage, action: impl FnOnce() -> T) -> T;
}

impl Probe for () {
    #[inline]
    fn measure<T>(&mut self, _: Stage, action: impl FnOnce() -> T) -> T {
        action()
    }
}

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
