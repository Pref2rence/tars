//! Shared host-wide concurrency slots and instrumentation counters for workspace tools.
// Workspace tools run only on Unix; elsewhere this code is compiled but unused.
#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Shared host-wide filesystem concurrency slots.
pub struct ToolResources {
    /// Shared semaphore gating concurrent filesystem operations across the host.
    pub slots: Arc<Semaphore>,
    /// Shared instrumentation counters for workspace tool executions across the host.
    pub counters: Arc<Counters>,
}

impl ToolResources {
    /// The host's actual-operation limit; zero admits no operations.
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(limit)),
            counters: Arc::new(Counters::default()),
        })
    }
}

/// Counters for actual operations; rejected parameters and permit waits do not
/// increment starts. Scan bytes count bytes actually returned by file reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support"))]
pub struct ToolMetrics {
    /// Number of filesystem operations started.
    pub started: usize,
    /// Number of blocking closures that have released their resources.
    pub completed: usize,
    /// Current number of actual blocking operations.
    pub active: usize,
    /// Highest observed number of simultaneous operations in this session.
    pub peak_active: usize,
    /// Actual file bytes scanned across all calls.
    pub scanned_bytes: usize,
}

/// Atomic instrumentation counters tracking workspace tool concurrency and scanned bytes.
#[derive(Default)]
pub struct Counters {
    /// Deterministic test-only counter recording wrapper entry before control checks.
    #[cfg(any(test, feature = "test-support"))]
    pub test_wrappers_entered: AtomicUsize,
    /// Number of actual operations started.
    pub started: AtomicUsize,
    /// Number of completed operations.
    pub completed: AtomicUsize,
    /// Current number of active operations.
    pub active: AtomicUsize,
    /// Peak concurrent operations observed.
    pub peak: AtomicUsize,
    /// Total file bytes returned across read calls.
    pub bytes: AtomicUsize,
}

impl Counters {
    /// Capture a consistent point-in-time [`ToolMetrics`] snapshot for assertions.
    #[cfg(any(test, feature = "test-support"))]
    pub fn snapshot(&self) -> ToolMetrics {
        ToolMetrics {
            started: self.started.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            active: self.active.load(Ordering::Relaxed),
            peak_active: self.peak.load(Ordering::Relaxed),
            scanned_bytes: self.bytes.load(Ordering::Relaxed),
        }
    }
}

pub(crate) struct OperationGuard {
    pub counters: Arc<Counters>,
    pub host_counters: Arc<Counters>,
    pub _local: OwnedSemaphorePermit,
    pub _host: OwnedSemaphorePermit,
}

impl OperationGuard {
    pub fn start(&self) {
        for counters in [&self.counters, &self.host_counters] {
            counters.started.fetch_add(1, Ordering::Relaxed);
            let active = counters.active.fetch_add(1, Ordering::Relaxed) + 1;
            counters.peak.fetch_max(active, Ordering::Relaxed);
        }
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        for counters in [&self.counters, &self.host_counters] {
            counters.active.fetch_sub(1, Ordering::Relaxed);
            counters.completed.fetch_add(1, Ordering::Relaxed);
        }
    }
}
