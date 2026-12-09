//! Error types for `normie-bench`.

use normie_core::store::StoreError;
use thiserror::Error;

/// Errors returned by `normie-bench` operations.
#[derive(Debug, Error)]
pub enum BenchError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database not found at {0}")]
    DbNotFound(String),
    #[error("memory sampling failed: {0}")]
    MemorySample(String),
    #[error("benchmark precondition failed: {0}")]
    Precondition(String),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
}
