//! Configurable Tokio runtime builder for Normie's sync and scheduler tasks.

use std::io;
use tokio::runtime::{Builder, Runtime};

/// Default worker thread count for the background sync runtime.
pub const DEFAULT_SYNC_WORKER_THREADS: usize = 2;

/// Maximum worker thread count permitted on iOS to keep memory footprint bounded.
pub const IOS_MAX_SYNC_WORKER_THREADS: usize = 2;

/// Default thread name prefix used by Normie's sync runtime workers.
pub const SYNC_RUNTIME_THREAD_NAME: &str = "normie-sync";

/// Configuration for building Normie's Tokio sync runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRuntimeConfig {
    pub worker_threads: usize,
    pub thread_name: String,
}

impl Default for SyncRuntimeConfig {
    fn default() -> Self {
        Self {
            worker_threads: DEFAULT_SYNC_WORKER_THREADS,
            thread_name: SYNC_RUNTIME_THREAD_NAME.to_string(),
        }
    }
}

impl SyncRuntimeConfig {
    /// Creates a new configuration with default worker count and thread name.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the requested worker thread count (clamped to platform bounds when built).
    pub fn with_worker_threads(mut self, worker_threads: usize) -> Self {
        self.worker_threads = worker_threads;
        self
    }

    /// Sets the Tokio worker thread name prefix.
    pub fn with_thread_name(mut self, thread_name: impl Into<String>) -> Self {
        self.thread_name = thread_name.into();
        self
    }

    /// Returns the effective worker thread count for the current target OS.
    pub fn effective_worker_threads(&self) -> usize {
        effective_worker_threads_for(self.worker_threads, std::env::consts::OS)
    }
}

/// Resolves the effective worker thread count for an explicit `target_os` (`"ios"`, `"macos"`, etc.).
///
/// Guarantees at least 1 worker thread on all platforms and caps workers at
/// [`IOS_MAX_SYNC_WORKER_THREADS`] on `"ios"`.
pub fn effective_worker_threads_for(requested: usize, target_os: &str) -> usize {
    let min_one = requested.max(1);
    if target_os == "ios" {
        min_one.min(IOS_MAX_SYNC_WORKER_THREADS)
    } else {
        min_one
    }
}

/// Builds a multi-threaded Tokio [`Runtime`] using `config` with platform bounds applied.
pub fn build_sync_runtime(config: &SyncRuntimeConfig) -> io::Result<Runtime> {
    Builder::new_multi_thread()
        .enable_all()
        .worker_threads(config.effective_worker_threads())
        .thread_name(&config.thread_name)
        .build()
}

/// Builds Normie's default multi-threaded Tokio sync [`Runtime`].
pub fn build_default_sync_runtime() -> io::Result<Runtime> {
    build_sync_runtime(&SyncRuntimeConfig::default())
}
