//! SQLite store with verbatim `v0.1.3` migrations, WAL single-writer actor, and read-only worker.

pub mod actor;
pub mod migrations;

pub use actor::{
    ApplyChangesBatch, ApplyChangesResult, BodyInput, DELETE_HOLD_MS, MAX_REJECTIONS,
    MessageLocator, PutBodiesResult, RecordActionResult, RollbackResult, Store, StoreConfig,
    StoreError, StoreStats, UndoResult,
};
pub use migrations::{MIGRATIONS, SchemaError, apply_migrations};
