//! Performance budgets and JSON report schema for `normie-bench`.

use serde::{Deserialize, Serialize};

/// Release performance budgets derived from `src/core/budgets.ts` and `docs/architecture/rust-rune-v0.2.md`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PerfBudgets {
    /// Cold start latency (SQLite open + `Unified Inbox` load + initial Rune frame), median in ms.
    pub cold_start_ms: f64,
    /// `j`/`k` virtualized scroll frame p95 latency in ms.
    pub key_move_p95_ms: f64,
    /// `Split` tab switch frame p95 latency in ms.
    pub split_switch_p95_ms: f64,
    /// `Account` filter switch frame p95 latency in ms.
    pub account_filter_p95_ms: f64,
    /// `Cmd+K` Command Palette open/filter frame p95 latency in ms.
    pub palette_p95_ms: f64,
    /// `Thread` Reader open/prefetch frame p95 latency in ms.
    pub thread_open_p95_ms: f64,
    /// `Done` triage frame p95 latency in ms.
    pub triage_done_p95_ms: f64,
    /// Local SQLite FTS5 search p95 latency in ms (Electron `searchMs` parity).
    pub search_p95_ms: f64,
    /// Settled process RSS memory ceiling in MB after idle + `PRAGMA shrink_memory`.
    pub settled_memory_mb: f64,
}

impl Default for PerfBudgets {
    fn default() -> Self {
        Self {
            cold_start_ms: 1500.0,
            key_move_p95_ms: 16.0,
            split_switch_p95_ms: 16.0,
            account_filter_p95_ms: 16.0,
            palette_p95_ms: 16.0,
            thread_open_p95_ms: 16.0,
            triage_done_p95_ms: 16.0,
            search_p95_ms: 100.0,
            settled_memory_mb: 400.0,
        }
    }
}

/// Summary statistics for a series of frame latencies (in milliseconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub samples: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl LatencyStats {
    /// Computes p50, p95, and max from raw latency samples (in ms).
    /// Returns infinity if `raw` is empty so empty measurements fail budget checks.
    pub fn from_samples(raw: &[f64]) -> Self {
        if raw.is_empty() {
            return Self {
                samples: 0,
                p50_ms: f64::INFINITY,
                p95_ms: f64::INFINITY,
                max_ms: f64::INFINITY,
            };
        }
        let mut sorted = raw.to_vec();
        sorted.sort_by(f64::total_cmp);
        let pct = |p: usize| -> f64 {
            let idx = ((p as f64 / 100.0) * sorted.len() as f64).floor() as usize;
            sorted[idx.min(sorted.len() - 1)]
        };
        Self {
            samples: sorted.len(),
            p50_ms: pct(50),
            p95_ms: pct(95),
            max_ms: *sorted.last().unwrap_or(&f64::INFINITY),
        }
    }
}

/// Cold-start latency measurements across repeated fresh opens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColdStartMetrics {
    pub samples_ms: Vec<f64>,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl ColdStartMetrics {
    /// Aggregates raw cold-start durations (in ms).
    pub fn from_samples(samples_ms: Vec<f64>) -> Self {
        let stats = LatencyStats::from_samples(&samples_ms);
        Self {
            samples_ms,
            median_ms: stats.p50_ms,
            p95_ms: stats.p95_ms,
            max_ms: stats.max_ms,
        }
    }
}

/// Interactive frame latency measurements across key UI paths.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InteractiveMetrics {
    pub key_move: LatencyStats,
    pub split_switch: LatencyStats,
    pub account_filter: LatencyStats,
    pub palette: LatencyStats,
    pub thread_open: LatencyStats,
    pub thread_open_cache_hits: usize,
    pub triage_done: LatencyStats,
    /// Local FTS5 search latency per query (Electron `searchMs` parity).
    pub search: LatencyStats,
    /// Total rows returned across all sampled searches; `0` means the queries never matched.
    pub search_matches: usize,
}

/// Process memory measurements before and after idle + `PRAGMA shrink_memory`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryMetrics {
    pub peak_rss_mb: f64,
    pub settled_rss_mb: f64,
    pub settled_footprint_mb: Option<f64>,
    pub sampler: String,
    pub writer_shrink_count: u64,
    pub reader_shrink_count: u64,
}

/// Result of checking a single metric against its [`PerfBudgets`] ceiling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetCheck {
    pub name: String,
    pub measured: f64,
    pub limit: f64,
    pub unit: String,
    pub passed: bool,
    pub detail: String,
}

/// Full benchmark output emitted in human-readable or `--json` form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReport {
    pub mode: String,
    pub source_db: String,
    pub total_messages: usize,
    pub total_threads: usize,
    pub inbox_rows_loaded: usize,
    pub cold_start: ColdStartMetrics,
    pub interactive: InteractiveMetrics,
    pub memory: MemoryMetrics,
    pub checks: Vec<BudgetCheck>,
    pub passed: bool,
}

impl BenchReport {
    /// Serializes the report as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

fn check_limit(
    name: &str,
    measured: f64,
    limit: f64,
    unit: &str,
    detail: String,
    require_samples: Option<usize>,
) -> BudgetCheck {
    let has_samples = require_samples.is_none_or(|n| n > 0);
    let passed = has_samples && measured.is_finite() && limit.is_finite() && measured <= limit;
    BudgetCheck {
        name: name.to_string(),
        measured,
        limit,
        unit: unit.to_string(),
        passed,
        detail,
    }
}

/// Evaluates every performance budget against `report`, returning individual checks and overall pass.
pub fn evaluate_budgets(report: &BenchReport, budgets: &PerfBudgets) -> (Vec<BudgetCheck>, bool) {
    let checks = vec![
        check_limit(
            "cold_start_ms",
            report.cold_start.median_ms,
            budgets.cold_start_ms,
            "ms",
            format!(
                "median {:.2} ms, p95 {:.2} ms, max {:.2} ms over {} runs",
                report.cold_start.median_ms,
                report.cold_start.p95_ms,
                report.cold_start.max_ms,
                report.cold_start.samples_ms.len()
            ),
            Some(report.cold_start.samples_ms.len()),
        ),
        check_limit(
            "key_move_p95_ms",
            report.interactive.key_move.p95_ms,
            budgets.key_move_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames)",
                report.interactive.key_move.p50_ms,
                report.interactive.key_move.p95_ms,
                report.interactive.key_move.max_ms,
                report.interactive.key_move.samples
            ),
            Some(report.interactive.key_move.samples),
        ),
        check_limit(
            "split_switch_p95_ms",
            report.interactive.split_switch.p95_ms,
            budgets.split_switch_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames)",
                report.interactive.split_switch.p50_ms,
                report.interactive.split_switch.p95_ms,
                report.interactive.split_switch.max_ms,
                report.interactive.split_switch.samples
            ),
            Some(report.interactive.split_switch.samples),
        ),
        check_limit(
            "account_filter_p95_ms",
            report.interactive.account_filter.p95_ms,
            budgets.account_filter_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames)",
                report.interactive.account_filter.p50_ms,
                report.interactive.account_filter.p95_ms,
                report.interactive.account_filter.max_ms,
                report.interactive.account_filter.samples
            ),
            Some(report.interactive.account_filter.samples),
        ),
        check_limit(
            "palette_p95_ms",
            report.interactive.palette.p95_ms,
            budgets.palette_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames)",
                report.interactive.palette.p50_ms,
                report.interactive.palette.p95_ms,
                report.interactive.palette.max_ms,
                report.interactive.palette.samples
            ),
            Some(report.interactive.palette.samples),
        ),
        check_limit(
            "thread_open_p95_ms",
            report.interactive.thread_open.p95_ms,
            budgets.thread_open_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames, {} prefetch hits)",
                report.interactive.thread_open.p50_ms,
                report.interactive.thread_open.p95_ms,
                report.interactive.thread_open.max_ms,
                report.interactive.thread_open.samples,
                report.interactive.thread_open_cache_hits
            ),
            Some(report.interactive.thread_open.samples),
        ),
        check_limit(
            "triage_done_p95_ms",
            report.interactive.triage_done.p95_ms,
            budgets.triage_done_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} frames)",
                report.interactive.triage_done.p50_ms,
                report.interactive.triage_done.p95_ms,
                report.interactive.triage_done.max_ms,
                report.interactive.triage_done.samples
            ),
            Some(report.interactive.triage_done.samples),
        ),
        check_limit(
            "search_p95_ms",
            report.interactive.search.p95_ms,
            budgets.search_p95_ms,
            "ms",
            format!(
                "p50 {:.2}, p95 {:.2}, max {:.2} ms ({} queries, {} matches)",
                report.interactive.search.p50_ms,
                report.interactive.search.p95_ms,
                report.interactive.search.max_ms,
                report.interactive.search.samples,
                report.interactive.search_matches
            ),
            Some(report.interactive.search.samples),
        ),
        check_limit(
            "settled_memory_mb",
            report.memory.settled_rss_mb,
            budgets.settled_memory_mb,
            "MB",
            format!(
                "settled RSS {:.1} MB (peak {:.1} MB, footprint {:?} MB, sampler={}, shrink w={} r={})",
                report.memory.settled_rss_mb,
                report.memory.peak_rss_mb,
                report
                    .memory
                    .settled_footprint_mb
                    .map(|v| (v * 10.0).round() / 10.0),
                report.memory.sampler,
                report.memory.writer_shrink_count,
                report.memory.reader_shrink_count
            ),
            None,
        ),
    ];

    let all_passed = checks.iter().all(|c| c.passed);
    (checks, all_passed)
}
