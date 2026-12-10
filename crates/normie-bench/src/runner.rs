//! Headless Rune + SQLite benchmark runner covering cold start, interactive frames, and RSS.

use crate::budgets::{
    BenchReport, ColdStartMetrics, InteractiveMetrics, LatencyStats, MemoryMetrics, PerfBudgets,
    evaluate_budgets,
};
use crate::error::BenchError;
use crate::memory::sample_process_memory;
use crate::synthetic::generate_synthetic_store;
use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Account, AccountKind, AccountStatus, ThreadRow};
use normie_core::store::{Store, StoreConfig};
use rune::{App, Env, Key, KeyEvent, Mods, Runtime};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static BENCH_TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

/// Default path to the 100k-message SQLite fixture.
pub const DEFAULT_FIXTURE_DB: &str = "bench/.fixtures/store-100k.sqlite";
/// Default message count when running `--smoke` or `--generate-synthetic` without `--messages`.
pub const DEFAULT_SYNTHETIC_MESSAGES: usize = 1_500;
/// Result limit passed to [`Store::search`] during the FTS5 search benchmark.
pub const BENCH_SEARCH_LIMIT: usize = 100;
/// Maximum number of store-derived text queries mixed into the search benchmark.
const MAX_DERIVED_SEARCH_QUERIES: usize = 4;

/// Database source for a `normie-bench` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BenchSource {
    /// Benchmark an existing SQLite database via an isolated temporary copy (never mutated in place).
    DbPath(PathBuf),
    /// Generate a seeded synthetic store in a temporary directory and benchmark it.
    Synthetic { message_count: usize },
    /// Generate a seeded synthetic store at `path`, then benchmark an isolated temporary copy.
    GenerateSynthetic { path: PathBuf, message_count: usize },
}

/// Configuration for [`run_bench`].
#[derive(Debug, Clone)]
pub struct BenchConfig {
    pub source: BenchSource,
    pub budgets: PerfBudgets,
    pub cold_start_iters: usize,
    pub key_move_steps: usize,
    pub split_switch_steps: usize,
    pub account_filter_steps: usize,
    pub palette_iters: usize,
    pub thread_open_steps: usize,
    pub triage_done_steps: usize,
    pub search_iters: usize,
    pub idle_shrink_after: Duration,
    pub settle_wait: Duration,
    pub json: bool,
}

impl BenchConfig {
    /// Full release benchmark configuration against `db_path` (such as `bench/.fixtures/store-100k.sqlite`).
    pub fn for_db(db_path: impl Into<PathBuf>) -> Self {
        Self {
            source: BenchSource::DbPath(db_path.into()),
            budgets: PerfBudgets::default(),
            cold_start_iters: 5,
            key_move_steps: 200,
            split_switch_steps: 40,
            account_filter_steps: 22,
            palette_iters: 20,
            thread_open_steps: 30,
            triage_done_steps: 30,
            search_iters: 30,
            idle_shrink_after: Duration::from_millis(500),
            settle_wait: Duration::from_millis(650),
            json: false,
        }
    }

    /// Fast CI / smoke configuration using a synthetic seeded store.
    pub fn smoke() -> Self {
        Self {
            source: BenchSource::Synthetic {
                message_count: DEFAULT_SYNTHETIC_MESSAGES,
            },
            budgets: PerfBudgets::default(),
            cold_start_iters: 3,
            key_move_steps: 40,
            // >= 21 samples per path so p95 drops single-frame CI runner scheduling spikes
            // instead of evaluating to max (`floor(0.95 * 21) = 19 < 20`).
            split_switch_steps: 22,
            account_filter_steps: 22,
            palette_iters: 6,
            thread_open_steps: 21,
            triage_done_steps: 21,
            search_iters: 21,
            idle_shrink_after: Duration::from_millis(150),
            settle_wait: Duration::from_millis(250),
            json: false,
        }
    }

    /// Fast smoke-sized configuration targeting an existing `db_path` (via an isolated temp copy).
    pub fn smoke_for_db(db_path: impl Into<PathBuf>) -> Self {
        let mut cfg = Self::smoke();
        cfg.source = BenchSource::DbPath(db_path.into());
        cfg
    }
}

struct TempBenchWorkspace {
    dir: PathBuf,
    working_db: PathBuf,
    themes_dir: PathBuf,
}

impl TempBenchWorkspace {
    fn new() -> Result<Self, BenchError> {
        let id = BENCH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-bench-work-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir)?;
        let working_db = dir.join("snapshot.sqlite");
        Ok(Self {
            dir,
            working_db,
            themes_dir,
        })
    }
}

impl Drop for TempBenchWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn copy_sqlite_snapshot(src: &Path, dst: &Path) -> Result<(), BenchError> {
    if !src.exists() {
        return Err(BenchError::DbNotFound(src.display().to_string()));
    }
    std::fs::copy(src, dst)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar_src = PathBuf::from(format!("{}{suffix}", src.display()));
        if sidecar_src.exists() {
            let sidecar_dst = PathBuf::from(format!("{}{suffix}", dst.display()));
            std::fs::copy(sidecar_src, sidecar_dst)?;
        }
    }
    Ok(())
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init overrides AppSpec::init")
}

fn load_accounts_from_store(store: &Store) -> Result<Vec<Account>, BenchError> {
    let accounts = store.with_reader(|conn| {
        let mut stmt = conn.prepare("SELECT id, kind, email FROM accounts ORDER BY rowid ASC")?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let kind_str: String = r.get(1)?;
            let email: String = r.get(2)?;
            let kind = match kind_str.as_str() {
                "gmail" => AccountKind::Gmail,
                "imap" => AccountKind::Imap,
                _ => AccountKind::Fake,
            };
            Ok(Account {
                id,
                kind,
                email,
                status: AccountStatus::Connected,
                identities: Vec::new(),
            })
        })?;
        rows.collect()
    })?;
    Ok(accounts)
}

fn query_db_counts(store: &Store) -> Result<(usize, usize), BenchError> {
    let (messages, threads) = store.with_reader(|conn| {
        let messages: i64 = conn.query_row("SELECT count(*) FROM messages", [], |r| r.get(0))?;
        let threads: i64 = conn.query_row("SELECT count(*) FROM threads", [], |r| r.get(0))?;
        Ok((messages.max(0) as usize, threads.max(0) as usize))
    })?;
    Ok((messages, threads))
}

fn open_headless_runtime(
    db_path: &Path,
    themes_dir: &Path,
    idle_shrink_after: Duration,
) -> Result<(Runtime<NormieApp>, Store), BenchError> {
    let store = Store::open_with_config(db_path, StoreConfig { idle_shrink_after })?;
    let store_handle = store.clone();
    let accounts = load_accounts_from_store(&store)?;
    let themes_dir = themes_dir.to_path_buf();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                None,
                themes_dir,
            )
            .expect("load NormieApp from benchmark store")
            .with_accounts(accounts)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    if rt.find("inbox-scroll").is_none() || rt.state.rows.is_empty() {
        return Err(BenchError::Precondition(
            "initial headless frame did not render non-empty Unified Inbox".to_string(),
        ));
    }

    Ok((rt, store_handle))
}

fn timed_key_frame(rt: &mut Runtime<NormieApp>, key: Key, mods: Mods) -> f64 {
    let t0 = Instant::now();
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
    t0.elapsed().as_secs_f64() * 1000.0
}

fn timed_text(rt: &mut Runtime<NormieApp>, ch: &str) -> f64 {
    timed_key_frame(rt, Key::Text(ch.to_string()), Mods::default())
}

fn timed_key(rt: &mut Runtime<NormieApp>, key: Key) -> f64 {
    timed_key_frame(rt, key, Mods::default())
}

fn timed_cmd(rt: &mut Runtime<NormieApp>, ch: char) -> f64 {
    timed_key_frame(
        rt,
        Key::Command(ch),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    )
}

fn wait_for_prefetch(rt: &Runtime<NormieApp>, key: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !rt.state.prefetcher.contains(key) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Splits `text` into ASCII-alphanumeric FTS5 tokens of 4+ characters that contain a letter.
fn search_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| token.len() >= 4 && token.chars().any(|c| c.is_ascii_alphabetic()))
        .map(str::to_string)
        .collect()
}

fn push_unique(list: &mut Vec<String>, token: String) {
    if !list.contains(&token) {
        list.push(token);
    }
}

/// Builds the search benchmark query pool mirroring Electron's `searchMs` mix.
///
/// Covers common/rare words, multi-word AND queries, quoted `subject:"..."` phrases, `from:` /
/// `is:unread` operators, and a deliberate no-match term (`zzzz`). Text terms are derived from
/// loaded `ThreadRow`s so the mix exercises the FTS5 index on both synthetic and real fixtures.
fn build_search_queries(rows: &[ThreadRow]) -> Vec<String> {
    let mut subject_tokens: Vec<String> = Vec::new();
    let mut sender_tokens: Vec<String> = Vec::new();
    let mut subject_phrase: Option<String> = None;
    for row in rows.iter().take(64) {
        let tokens = search_tokens(&row.subject);
        if subject_phrase.is_none()
            && let [first, second, ..] = tokens.as_slice()
        {
            subject_phrase = Some(format!("{first} {second}"));
        }
        for token in tokens {
            push_unique(&mut subject_tokens, token);
        }
        for token in search_tokens(&row.from) {
            push_unique(&mut sender_tokens, token);
        }
    }
    if subject_tokens.is_empty() {
        // FTS5 indexes the message body, and `snippet` copies it, so it is a safe last resort.
        for row in rows.iter().take(64) {
            for token in search_tokens(&row.snippet) {
                push_unique(&mut subject_tokens, token);
            }
        }
    }

    let mut queries: Vec<String> = Vec::new();
    if let Some(phrase) = &subject_phrase {
        queries.push(phrase.clone());
        queries.push(format!("subject:\"{phrase}\""));
    } else if let [first, second, ..] = subject_tokens.as_slice() {
        queries.push(format!("{first} {second}"));
    }
    for token in subject_tokens.iter().take(MAX_DERIVED_SEARCH_QUERIES) {
        queries.push(token.clone());
    }
    if let Some(token) = sender_tokens.first() {
        queries.push(format!("from:{token}"));
    }
    queries.push("is:unread".to_string());
    // Deliberate no-match term from the Electron `searchMs` mix so misses are measured too.
    queries.push("zzzz".to_string());
    queries
}

/// Runs the full benchmark suite according to `config` and returns a structured [`BenchReport`].
pub fn run_bench(config: &BenchConfig) -> Result<BenchReport, BenchError> {
    let workspace = TempBenchWorkspace::new()?;
    let (mode, source_db) = match &config.source {
        BenchSource::DbPath(path) => {
            copy_sqlite_snapshot(path, &workspace.working_db)?;
            ("db".to_string(), path.display().to_string())
        }
        BenchSource::Synthetic { message_count } => {
            generate_synthetic_store(&workspace.working_db, *message_count)?;
            (
                "smoke".to_string(),
                format!("synthetic://{message_count}-messages"),
            )
        }
        BenchSource::GenerateSynthetic {
            path,
            message_count,
        } => {
            generate_synthetic_store(path, *message_count)?;
            copy_sqlite_snapshot(path, &workspace.working_db)?;
            ("synthetic".to_string(), path.display().to_string())
        }
    };

    let cold_iters = config.cold_start_iters.max(1);
    let mut cold_samples_ms = Vec::with_capacity(cold_iters);
    let mut active: Option<(Runtime<NormieApp>, Store)> = None;

    for _ in 0..cold_iters {
        // Drop previous runtime/store before timing the next fresh open.
        drop(active.take());
        let t0 = Instant::now();
        let pair = open_headless_runtime(
            &workspace.working_db,
            &workspace.themes_dir,
            config.idle_shrink_after,
        )?;
        cold_samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        active = Some(pair);
    }

    let (mut rt, store) = active.expect("at least one cold start iteration");
    let (total_messages, total_threads) = query_db_counts(&store)?;
    let inbox_rows_loaded = rt.state.all_rows.len();

    // Warm up layout measurement reads before sampling interactive frames.
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // Derived from the full inbox before triage so the query pool stays varied.
    let search_queries = build_search_queries(&rt.state.all_rows);
    if search_queries.is_empty() {
        return Err(BenchError::Precondition(
            "no FTS5 search queries could be derived from the benchmark store".to_string(),
        ));
    }

    // 1. j / k virtualized scroll
    let max_move = rt.state.rows.len().saturating_sub(1);
    let down_steps = (config.key_move_steps / 2).max(1).min(max_move);
    let up_steps = (config.key_move_steps - down_steps).min(down_steps);
    let mut key_move_ms = Vec::with_capacity(down_steps + up_steps);
    for _ in 0..down_steps {
        key_move_ms.push(timed_text(&mut rt, "j"));
    }
    for _ in 0..up_steps {
        key_move_ms.push(timed_text(&mut rt, "k"));
    }

    // 2. Split tab switching
    let split_steps = config.split_switch_steps.max(1);
    let mut split_switch_ms = Vec::with_capacity(split_steps);
    for _ in 0..split_steps {
        split_switch_ms.push(timed_key(&mut rt, Key::Tab));
    }
    rt.state.open_split("inbox", None);
    rt.frame(1.0 / 60.0);

    // 3. Account filter switching
    let acct_count = rt.state.accounts.len();
    if acct_count == 0 {
        return Err(BenchError::Precondition(
            "benchmark store must have at least one account".to_string(),
        ));
    }
    let filter_steps = config.account_filter_steps.max(2);
    let mut account_filter_ms = Vec::with_capacity(filter_steps);
    for i in 0..filter_steps {
        let key_str = if i % 2 == 1 {
            "0"
        } else if acct_count >= 2 && (i / 2) % 2 == 1 {
            "2"
        } else {
            "1"
        };
        account_filter_ms.push(timed_text(&mut rt, key_str));
    }
    if rt.state.account_filter.is_some() {
        account_filter_ms.push(timed_text(&mut rt, "0"));
    }

    // 4. Cmd+K Command Palette open, fuzzy filter, and close
    let palette_iters = config.palette_iters.max(1);
    let mut palette_ms = Vec::with_capacity(palette_iters * 6);
    for _ in 0..palette_iters {
        palette_ms.push(timed_cmd(&mut rt, 'k'));
        if !rt.state.palette.open {
            return Err(BenchError::Precondition(
                "Cmd+K failed to open Command Palette".to_string(),
            ));
        }
        for ch in ["d", "o", "n", "e"] {
            palette_ms.push(timed_text(&mut rt, ch));
        }
        palette_ms.push(timed_key(&mut rt, Key::Escape));
        if rt.state.palette.open {
            return Err(BenchError::Precondition(
                "Escape failed to close Command Palette".to_string(),
            ));
        }
    }

    // 5. Thread Reader open + 32-Thread LRU prefetch stepping
    rt.state.select_index(0, None);
    rt.frame(1.0 / 60.0);
    let open_steps = config.thread_open_steps.max(1).min(rt.state.rows.len());
    let mut thread_open_ms = Vec::with_capacity(open_steps);
    let mut thread_open_cache_hits = 0usize;

    let first_key = rt.state.rows[0].key.clone();
    if wait_for_prefetch(&rt, &first_key, Duration::from_millis(300)) {
        thread_open_cache_hits += 1;
    }
    thread_open_ms.push(timed_key(&mut rt, Key::Enter));
    if rt.state.reader.is_none() {
        return Err(BenchError::Precondition(
            "Enter failed to open Thread Reader".to_string(),
        ));
    }
    for step in 1..open_steps {
        let next_key = rt.state.rows[step].key.clone();
        if wait_for_prefetch(&rt, &next_key, Duration::from_millis(150)) {
            thread_open_cache_hits += 1;
        }
        thread_open_ms.push(timed_text(&mut rt, "j"));
    }
    timed_key(&mut rt, Key::Escape);
    if rt.state.reader.is_some() {
        return Err(BenchError::Precondition(
            "Escape failed to close Thread Reader".to_string(),
        ));
    }

    // 6. Triage Done (`e`) on the isolated temp copy
    rt.state.select_index(0, None);
    rt.frame(1.0 / 60.0);
    let rows_before_done = rt.state.rows.len();
    let done_steps = config.triage_done_steps.max(1).min(rows_before_done);
    let mut triage_done_ms = Vec::with_capacity(done_steps);
    for _ in 0..done_steps {
        triage_done_ms.push(timed_text(&mut rt, "e"));
    }
    if rt.state.rows.len() != rows_before_done - done_steps {
        return Err(BenchError::Precondition(format!(
            "Done triage expected {} remaining rows, found {}",
            rows_before_done - done_steps,
            rt.state.rows.len()
        )));
    }

    // 7. Local FTS5 search latency (`Store::search`), Electron `searchMs` parity
    // Warm every query once so cold page-cache / connection setup does not skew the samples,
    // matching the frame warm-up above.
    for query in &search_queries {
        let _ = store.search(query, None, BENCH_SEARCH_LIMIT)?;
    }
    let search_iters = config.search_iters.max(1);
    let mut search_ms = Vec::with_capacity(search_iters);
    let mut search_matches = 0usize;
    for i in 0..search_iters {
        let query = &search_queries[i % search_queries.len()];
        let t0 = Instant::now();
        let hits = store.search(query, None, BENCH_SEARCH_LIMIT)?;
        search_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        search_matches += hits.len();
    }
    if search_matches == 0 {
        return Err(BenchError::Precondition(
            "FTS5 search benchmark returned zero matches across all queries".to_string(),
        ));
    }

    // 8. Peak & settled RSS memory after idle + PRAGMA shrink_memory
    let peak_mem = sample_process_memory()?;
    let wait_dur = config
        .settle_wait
        .max(config.idle_shrink_after + Duration::from_millis(50));
    std::thread::sleep(wait_dur);

    let shrink_deadline = Instant::now() + Duration::from_millis(750);
    let mut stats = store.stats()?;
    while (stats.writer_shrink_count == 0 || stats.reader_shrink_count == 0)
        && Instant::now() < shrink_deadline
    {
        std::thread::sleep(Duration::from_millis(25));
        stats = store.stats()?;
    }
    if stats.writer_shrink_count == 0 {
        store.with_writer(|conn| conn.pragma_update(None, "shrink_memory", ""))?;
    }
    if stats.reader_shrink_count == 0 {
        store.with_reader(|conn| conn.pragma_update(None, "shrink_memory", ""))?;
    }

    let settled_mem = sample_process_memory()?;

    let mut report = BenchReport {
        mode,
        source_db,
        total_messages,
        total_threads,
        inbox_rows_loaded,
        cold_start: ColdStartMetrics::from_samples(cold_samples_ms),
        interactive: InteractiveMetrics {
            key_move: LatencyStats::from_samples(&key_move_ms),
            split_switch: LatencyStats::from_samples(&split_switch_ms),
            account_filter: LatencyStats::from_samples(&account_filter_ms),
            palette: LatencyStats::from_samples(&palette_ms),
            thread_open: LatencyStats::from_samples(&thread_open_ms),
            thread_open_cache_hits,
            triage_done: LatencyStats::from_samples(&triage_done_ms),
            search: LatencyStats::from_samples(&search_ms),
            search_matches,
        },
        memory: MemoryMetrics {
            peak_rss_mb: peak_mem.rss_mb.max(settled_mem.rss_mb),
            settled_rss_mb: settled_mem.rss_mb,
            settled_footprint_mb: settled_mem.footprint_mb,
            sampler: settled_mem.sampler,
            writer_shrink_count: stats.writer_shrink_count,
            reader_shrink_count: stats.reader_shrink_count,
        },
        checks: Vec::new(),
        passed: false,
    };

    let (checks, passed) = evaluate_budgets(&report, &config.budgets);
    report.checks = checks;
    report.passed = passed;
    Ok(report)
}
