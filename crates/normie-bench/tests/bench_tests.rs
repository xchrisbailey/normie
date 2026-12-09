use normie_bench::{
    BenchConfig, BenchReport, CliAction, ColdStartMetrics, InteractiveMetrics, LatencyStats,
    MemoryMetrics, PerfBudgets, evaluate_budgets, generate_synthetic_store, parse_cli_args,
    run_bench, sample_process_memory,
};
use normie_core::store::Store;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempBenchDir {
    dir: PathBuf,
}

impl TempBenchDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-bench-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sample_passing_report() -> BenchReport {
    BenchReport {
        mode: "synthetic".to_string(),
        source_db: "synthetic://smoke".to_string(),
        total_messages: 1_200,
        total_threads: 400,
        inbox_rows_loaded: 200,
        cold_start: ColdStartMetrics {
            samples_ms: vec![120.0, 115.0, 110.0],
            median_ms: 115.0,
            p95_ms: 120.0,
            max_ms: 120.0,
        },
        interactive: InteractiveMetrics {
            key_move: LatencyStats {
                samples: 50,
                p50_ms: 1.2,
                p95_ms: 2.5,
                max_ms: 3.1,
            },
            split_switch: LatencyStats {
                samples: 20,
                p50_ms: 1.8,
                p95_ms: 3.4,
                max_ms: 4.0,
            },
            account_filter: LatencyStats {
                samples: 10,
                p50_ms: 1.9,
                p95_ms: 3.8,
                max_ms: 4.2,
            },
            palette: LatencyStats {
                samples: 20,
                p50_ms: 1.1,
                p95_ms: 2.2,
                max_ms: 2.9,
            },
            thread_open: LatencyStats {
                samples: 15,
                p50_ms: 0.9,
                p95_ms: 2.0,
                max_ms: 2.5,
            },
            thread_open_cache_hits: 15,
            triage_done: LatencyStats {
                samples: 15,
                p50_ms: 1.5,
                p95_ms: 3.1,
                max_ms: 4.0,
            },
            search: LatencyStats {
                samples: 20,
                p50_ms: 2.0,
                p95_ms: 4.5,
                max_ms: 6.0,
            },
            search_matches: 340,
        },
        memory: MemoryMetrics {
            peak_rss_mb: 110.0,
            settled_rss_mb: 95.0,
            settled_footprint_mb: Some(88.0),
            sampler: "mach_task_basic_info".to_string(),
            writer_shrink_count: 1,
            reader_shrink_count: 1,
        },
        checks: Vec::new(),
        passed: false,
    }
}

#[test]
fn budgets_pass_within_limits_and_fail_on_regression() {
    let budgets = PerfBudgets::default();
    assert_eq!(budgets.cold_start_ms, 1500.0);
    assert_eq!(budgets.key_move_p95_ms, 16.0);
    assert_eq!(budgets.split_switch_p95_ms, 16.0);
    assert_eq!(budgets.account_filter_p95_ms, 16.0);
    assert_eq!(budgets.palette_p95_ms, 16.0);
    assert_eq!(budgets.thread_open_p95_ms, 16.0);
    assert_eq!(budgets.triage_done_p95_ms, 16.0);
    assert_eq!(budgets.search_p95_ms, 100.0);
    assert_eq!(budgets.settled_memory_mb, 400.0);

    let mut ok_report = sample_passing_report();
    let (checks, passed) = evaluate_budgets(&ok_report, &budgets);
    assert!(passed, "expected budgets to pass: {checks:?}");
    assert_eq!(checks.len(), 9);
    assert!(checks.iter().all(|c| c.passed));

    ok_report.checks = checks;
    ok_report.passed = passed;
    let json_text = ok_report.to_json_pretty().expect("serialize report json");
    let parsed: serde_json::Value = serde_json::from_str(&json_text).expect("valid json");
    assert_eq!(parsed["passed"], true);
    assert_eq!(parsed["checks"].as_array().map(Vec::len), Some(9));
    assert!(parsed["cold_start"]["median_ms"].is_number());
    assert!(parsed["interactive"]["key_move"]["p95_ms"].is_number());
    assert!(parsed["interactive"]["search"]["p95_ms"].is_number());
    assert!(parsed["memory"]["settled_rss_mb"].is_number());

    // Regress interactive p95 above 16 ms -> must fail that check and overall passed=false.
    let mut slow_report = sample_passing_report();
    slow_report.interactive.key_move.p95_ms = 16.5;
    let (checks, passed) = evaluate_budgets(&slow_report, &budgets);
    assert!(!passed, "expected >16ms p95 to fail budget");
    let key_check = checks
        .iter()
        .find(|c| c.name == "key_move_p95_ms")
        .expect("key_move_p95_ms check");
    assert!(!key_check.passed);

    // Regress cold start above 1500 ms -> must fail.
    let mut cold_report = sample_passing_report();
    cold_report.cold_start.median_ms = 1501.0;
    let (checks, passed) = evaluate_budgets(&cold_report, &budgets);
    assert!(!passed, "expected >1500ms cold start to fail budget");
    assert!(
        checks
            .iter()
            .any(|c| c.name == "cold_start_ms" && !c.passed)
    );

    // Regress local FTS5 search above 100 ms -> must fail.
    let mut search_report = sample_passing_report();
    search_report.interactive.search.p95_ms = 101.0;
    let (checks, passed) = evaluate_budgets(&search_report, &budgets);
    assert!(!passed, "expected >100ms search p95 to fail budget");
    assert!(
        checks
            .iter()
            .any(|c| c.name == "search_p95_ms" && !c.passed)
    );

    // Regress settled memory above 400 MB -> must fail.
    let mut mem_report = sample_passing_report();
    mem_report.memory.settled_rss_mb = 401.0;
    let (checks, passed) = evaluate_budgets(&mem_report, &budgets);
    assert!(!passed, "expected >400MB settled RSS to fail budget");
    assert!(
        checks
            .iter()
            .any(|c| c.name == "settled_memory_mb" && !c.passed)
    );
}

#[test]
fn synthetic_store_seeds_multi_account_html_threads_and_samples_process_memory() {
    let tmp = TempBenchDir::new("synthetic");
    let db_path = tmp.dir.join("synthetic.sqlite");
    let stats = generate_synthetic_store(&db_path, 300).expect("generate synthetic store");
    assert_eq!(stats.message_count, 300);
    assert!(stats.thread_count >= 100);
    assert!(stats.inbox_thread_count >= 60);
    assert_eq!(stats.account_count, 2);
    assert!(db_path.exists());

    let store = Store::open(&db_path).expect("reopen synthetic store");
    let rows = store.unified_inbox(500).expect("query unified inbox");
    assert_eq!(rows.len(), stats.inbox_thread_count);
    assert!(rows.iter().any(|r| r.tags.newsletter));
    assert!(rows.iter().any(|r| r.tags.vip));
    assert!(rows.iter().any(|r| r.account_id == "fake:me@example.com"));
    assert!(rows.iter().any(|r| r.account_id == "fake:work@acme.com"));

    let mem = sample_process_memory().expect("sample process memory");
    assert!(mem.rss_mb > 1.0 && mem.rss_mb < 4096.0);
    assert!(!mem.sampler.is_empty());
}

#[test]
fn smoke_benchmark_executes_all_paths_fails_on_regression_and_never_mutates_source_db() {
    let mut smoke_cfg = BenchConfig::smoke();
    // Unoptimized debug builds (`cargo test`) run Taffy/Parley ~15x slower than `--release`;
    // release latency budgets (`<= 16 ms`) are enforced directly in release builds.
    if cfg!(debug_assertions) {
        smoke_cfg.budgets.key_move_p95_ms = 500.0;
        smoke_cfg.budgets.split_switch_p95_ms = 500.0;
        smoke_cfg.budgets.account_filter_p95_ms = 500.0;
        smoke_cfg.budgets.palette_p95_ms = 500.0;
        smoke_cfg.budgets.thread_open_p95_ms = 500.0;
        smoke_cfg.budgets.triage_done_p95_ms = 500.0;
    }

    let smoke_report = run_bench(&smoke_cfg).expect("run smoke bench");
    assert!(
        smoke_report.passed,
        "expected smoke bench to pass configured budgets: {:?}",
        smoke_report.checks
    );
    assert_eq!(smoke_report.checks.len(), 9);
    assert!(smoke_report.cold_start.samples_ms.len() >= 2);
    assert!(smoke_report.interactive.key_move.samples >= 20);
    assert!(smoke_report.interactive.split_switch.samples >= 6);
    assert!(smoke_report.interactive.account_filter.samples >= 4);
    assert!(smoke_report.interactive.palette.samples >= 6);
    assert!(smoke_report.interactive.thread_open.samples >= 5);
    assert!(smoke_report.interactive.thread_open_cache_hits > 0);
    assert!(smoke_report.interactive.triage_done.samples >= 5);
    assert!(smoke_report.interactive.search.samples >= 5);
    assert!(
        smoke_report.interactive.search_matches > 0,
        "expected FTS5 search queries to match rows: {:?}",
        smoke_report.interactive.search
    );
    assert!(smoke_report.memory.writer_shrink_count >= 1);
    assert!(smoke_report.memory.reader_shrink_count >= 1);
    assert!(smoke_report.memory.settled_rss_mb > 0.0);

    // Violating a budget in an actual run must set `passed = false`.
    let mut failing_cfg = BenchConfig::smoke();
    failing_cfg.cold_start_iters = 1;
    failing_cfg.key_move_steps = 4;
    failing_cfg.split_switch_steps = 2;
    failing_cfg.account_filter_steps = 2;
    failing_cfg.palette_iters = 1;
    failing_cfg.thread_open_steps = 2;
    failing_cfg.triage_done_steps = 2;
    failing_cfg.budgets.key_move_p95_ms = 0.0001;
    let failing_report = run_bench(&failing_cfg).expect("run failing-budget bench");
    assert!(
        !failing_report.passed,
        "expected sub-microsecond budget to fail"
    );
    assert!(
        failing_report
            .checks
            .iter()
            .any(|c| c.name == "key_move_p95_ms" && !c.passed)
    );

    // Non-destructive verification against an on-disk fixture DB.
    let tmp = TempBenchDir::new("nondestructive");
    let fixture_db = tmp.dir.join("fixture.sqlite");
    generate_synthetic_store(&fixture_db, 300).expect("seed fixture");
    let before_bytes = std::fs::read(&fixture_db).expect("read fixture bytes before");

    let mut cfg = BenchConfig::smoke_for_db(&fixture_db);
    cfg.cold_start_iters = 2;
    if cfg!(debug_assertions) {
        cfg.budgets.key_move_p95_ms = 500.0;
        cfg.budgets.split_switch_p95_ms = 500.0;
        cfg.budgets.account_filter_p95_ms = 500.0;
        cfg.budgets.palette_p95_ms = 500.0;
        cfg.budgets.thread_open_p95_ms = 500.0;
        cfg.budgets.triage_done_p95_ms = 500.0;
    }
    let db_report = run_bench(&cfg).expect("run bench against fixture copy");
    assert!(
        db_report.passed,
        "expected fixture bench to pass: {:?}",
        db_report.checks
    );

    let after_bytes = std::fs::read(&fixture_db).expect("read fixture bytes after");
    assert_eq!(
        before_bytes, after_bytes,
        "normie-bench must never mutate the source sqlite file"
    );
    let wal_path = tmp.dir.join("fixture.sqlite-wal");
    let shm_path = tmp.dir.join("fixture.sqlite-shm");
    assert!(
        !wal_path.exists() && !shm_path.exists(),
        "normie-bench must not create WAL/SHM sidecars next to source db"
    );
}

#[test]
fn cli_parses_flags_and_binary_outputs_valid_json_and_fails_on_missing_db() {
    let args: Vec<String> = [
        "--db",
        "/tmp/custom.sqlite",
        "--json",
        "--cold-start-iters",
        "4",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let parsed = parse_cli_args(&args).expect("parse --db --json");
    assert!(matches!(parsed, CliAction::Run(_)));
    if let CliAction::Run(tag) = parsed {
        assert_eq!(tag.db, Some(PathBuf::from("/tmp/custom.sqlite")));
        assert!(tag.json);
        assert_eq!(tag.cold_start_iters, Some(4));
    }

    assert!(parse_cli_args(&["--smoke".to_string(), "--db".to_string(), "x".to_string()]).is_err());

    let bin = env!("CARGO_BIN_EXE_normie-bench");
    let help = Command::new(bin)
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success());

    let missing = Command::new(bin)
        .args(["--db", "/nonexistent/normie-missing-store.sqlite"])
        .output()
        .expect("run missing db");
    assert!(!missing.status.success(), "missing db must exit non-zero");

    // Note: in debug test binary builds, `--generate-synthetic` uses default 16ms budgets which
    // only pass in `--release`; verify `--generate-synthetic` creates the DB and emits valid JSON.
    let tmp = TempBenchDir::new("cli-json");
    let synth_path = tmp.dir.join("cli-synth.sqlite");
    let out = Command::new(bin)
        .args([
            "--generate-synthetic",
            synth_path.to_str().expect("utf8 path"),
            "--messages",
            "300",
            "--cold-start-iters",
            "1",
            "--json",
        ])
        .output()
        .expect("run --generate-synthetic --json");
    assert!(synth_path.exists(), "synthetic sqlite must be generated");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("binary --json output must be valid JSON");
    assert_eq!(parsed["mode"], "synthetic");
    assert_eq!(parsed["total_messages"], 300);
    assert_eq!(parsed["checks"].as_array().map(Vec::len), Some(9));
}
