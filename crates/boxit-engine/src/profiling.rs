//! Optional per-operation timings. Pack and unpack are inclusive wall times
//! of the writer and reader. I/O times are summed across workers and overlap
//! those intervals; neither adding them nor subtracting them gives codec time.

use std::env;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Walk,
    Index,
    Read,
    Pack,
    Unpack,
    CreateFiles,
    Write,
    Commit,
}

/// The default keeps the clock, allocations and atomic updates off the I/O path.
#[derive(Clone, Default)]
pub(crate) struct Phases(Option<Arc<[AtomicU64; 8]>>);

impl Phases {
    pub(crate) fn from_env() -> Self {
        Self::new(env::var("BOXIT_BENCH_PHASES").as_deref() == Ok("1"))
    }

    pub(crate) fn new(enabled: bool) -> Self {
        Self(enabled.then(Arc::default))
    }

    pub(crate) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn measure<T>(&self, phase: Phase, work: impl FnOnce() -> T) -> T {
        let Some(times) = &self.0 else {
            return work();
        };
        let start = Instant::now();
        let result = work();
        times[phase as usize].fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }

    pub(crate) fn diagnostic(&self, operation: &str) -> Option<String> {
        let times = self.0.as_ref()?;
        let ns = |phase: Phase| times[phase as usize].load(Ordering::Relaxed);
        Some(format!(
            "BOXIT_BENCH_PHASES op={operation} walk_ns={} index_ns={} read_ns={} pack_ns={} \
             unpack_ns={} create_files_ns={} write_ns={} commit_ns={}",
            ns(Phase::Walk),
            ns(Phase::Index),
            ns(Phase::Read),
            ns(Phase::Pack),
            ns(Phase::Unpack),
            ns(Phase::CreateFiles),
            ns(Phase::Write),
            ns(Phase::Commit),
        ))
    }

    pub(crate) fn report(&self, operation: &str) {
        if let Some(line) = self.diagnostic(operation) {
            // A closed stderr must not turn a committed operation into a failure.
            let _ = writeln!(io::stderr().lock(), "{line}");
        }
    }
}
