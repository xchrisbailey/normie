//! SQLite store with verbatim `v0.1.3` migrations, WAL single-writer actor, and read-only worker.

pub mod actor;
pub mod migrations;

pub use actor::{
    ApplyChangesBatch, ApplyChangesResult, BodyInput, MessageLocator, PutBodiesResult, Store,
    StoreConfig, StoreError, StoreStats,
};
pub use migrations::{MIGRATIONS, SchemaError, apply_migrations};
