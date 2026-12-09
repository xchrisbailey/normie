//! 100k-message performance benchmark harness and budget enforcement for Normie.

pub mod budgets;
pub mod cli;
pub mod error;
pub mod memory;
pub mod runner;
pub mod synthetic;

pub use budgets::{
    BenchReport, BudgetCheck, ColdStartMetrics, InteractiveMetrics, LatencyStats, MemoryMetrics,
    PerfBudgets, evaluate_budgets,
};
pub use cli::{BenchConfigTag, CliAction, format_human_report, parse_cli_args};
pub use error::BenchError;
pub use memory::{ProcessMemorySample, sample_process_memory};
pub use runner::{
    BenchConfig, BenchSource, DEFAULT_FIXTURE_DB, DEFAULT_SYNTHETIC_MESSAGES, run_bench,
};
pub use synthetic::{SyntheticStoreStats, generate_synthetic_store, remove_sqlite_files};
