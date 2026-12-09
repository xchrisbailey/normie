//! CLI argument parsing and formatting for the `normie-bench` binary.

use crate::budgets::BenchReport;
use crate::runner::{BenchConfig, BenchSource, DEFAULT_FIXTURE_DB, DEFAULT_SYNTHETIC_MESSAGES};
use std::path::PathBuf;

/// Parsed CLI command for `normie-bench`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Run(BenchConfigTag),
}

/// Tag wrapper around `BenchConfig` fields parsed from CLI args.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchConfigTag {
    pub db: Option<PathBuf>,
    pub generate_synthetic: Option<PathBuf>,
    pub smoke: bool,
    pub messages: usize,
    pub cold_start_iters: Option<usize>,
    pub json: bool,
}

impl BenchConfigTag {
    /// Materializes a [`BenchConfig`] from parsed CLI flags.
    pub fn into_config(self) -> BenchConfig {
        let mut cfg = if self.smoke {
            BenchConfig::smoke()
        } else if let Some(path) = self.generate_synthetic {
            let mut c = BenchConfig::for_db(&path);
            c.source = BenchSource::GenerateSynthetic {
                path,
                message_count: self.messages,
            };
            c
        } else {
            let path = self.db.unwrap_or_else(|| PathBuf::from(DEFAULT_FIXTURE_DB));
            BenchConfig::for_db(path)
        };

        if let BenchSource::Synthetic { message_count } = &mut cfg.source {
            *message_count = self.messages;
        }
        if let Some(iters) = self.cold_start_iters {
            cfg.cold_start_iters = iters.max(1);
        }
        cfg.json = self.json;
        cfg
    }
}

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_cli_args(args: &[String]) -> Result<CliAction, String> {
    let mut db: Option<PathBuf> = None;
    let mut generate_synthetic: Option<PathBuf> = None;
    let mut smoke = false;
    let mut messages = DEFAULT_SYNTHETIC_MESSAGES;
    let mut cold_start_iters: Option<usize> = None;
    let mut json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(CliAction::Help),
            "--smoke" => smoke = true,
            "--json" => json = true,
            "--db" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--db requires a path argument".to_string())?;
                db = Some(PathBuf::from(val));
            }
            "--generate-synthetic" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--generate-synthetic requires a path argument".to_string())?;
                generate_synthetic = Some(PathBuf::from(val));
            }
            "--messages" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--messages requires a numeric argument".to_string())?;
                messages = val
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --messages value '{val}': {e}"))?;
            }
            "--cold-start-iters" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "--cold-start-iters requires a numeric argument".to_string())?;
                cold_start_iters = Some(
                    val.parse::<usize>()
                        .map_err(|e| format!("invalid --cold-start-iters value '{val}': {e}"))?,
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    if smoke && (db.is_some() || generate_synthetic.is_some()) {
        return Err("--smoke cannot be combined with --db or --generate-synthetic".to_string());
    }
    if db.is_some() && generate_synthetic.is_some() {
        return Err("--db cannot be combined with --generate-synthetic".to_string());
    }

    Ok(CliAction::Run(BenchConfigTag {
        db,
        generate_synthetic,
        smoke,
        messages,
        cold_start_iters,
        json,
    }))
}

/// Formats a human-readable summary table for `report`.
pub fn format_human_report(report: &BenchReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "[normie-bench] mode={} source={} messages={} threads={} inbox_loaded={}",
        report.mode,
        report.source_db,
        report.total_messages,
        report.total_threads,
        report.inbox_rows_loaded
    ));
    for check in &report.checks {
        let tag = if check.passed { "ok  " } else { "FAIL" };
        lines.push(format!(
            "[normie-bench] {tag} {:<22} {:>7.2} / {:>6.1} {:<2}  {}",
            check.name, check.measured, check.limit, check.unit, check.detail
        ));
    }
    lines.push(format!(
        "[normie-bench] result: {}",
        if report.passed { "PASS" } else { "FAIL" }
    ));
    lines.join("\n")
}
