//! Extensible `rune-headless` smoke suite verifying fonts, virtualized `Unified Inbox`,
//! `j`/`k` navigation, `Done` persistence, and headless `--tree` tooling.

use crate::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, Family, Key, KeyEvent, Mods, TextStyle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SMOKE_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempSmokeDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempSmokeDir {
    fn new() -> Result<Self, String> {
        let id = SMOKE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-rune-smoke-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create smoke dir: {e}"))?;
        let db = dir.join("normie-smoke.sqlite");
        Ok(Self { dir, db })
    }
}

impl Drop for TempSmokeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init overrides AppSpec::init")
}

/// Runs the `rune-headless` smoke suite against a seeded fake SQLite store.
pub fn run_smoke_suite() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed smoke store: {e}"))?;

    let expected_rows = store
        .unified_inbox(100)
        .map_err(|e| format!("query smoke inbox: {e}"))?;
    if expected_rows.len() < 10 {
        return Err(format!(
            "expected >= 10 seeded threads, found {}",
            expected_rows.len()
        ));
    }
    let second_thread_key = expected_rows[1].thread_key.clone();
    let second_account_id = expected_rows[1].account_id.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("load NormieApp from seeded store")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Verify bundled Geist & Katagami font families measure cleanly without error.
    for family in [
        Family::Sans,
        Family::Mono,
        Family::Named("Geist"),
        Family::Named("Geist Mono"),
        Family::Named("Geist Serif"),
        Family::Named("Katagami Sans"),
        Family::Named("Katagami Round"),
        Family::Named("Katagami Text"),
        Family::Named("Katagami Serif"),
        Family::Named("Katagami Mono"),
    ] {
        let (w, h) = rt.text.measure(
            "Unified Inbox",
            TextStyle::new(13.0, 400.0).family(family),
            2.0,
        );
        if w <= 0.0 || h <= 0.0 {
            return Err(format!("bundled font family {family:?} failed to shape"));
        }
    }

    // Verify virtualized Unified Inbox elements and accessibility tree rendered.
    if rt.find("top-bar").is_none() || rt.find("inbox-scroll").is_none() {
        return Err("missing top-bar or inbox-scroll in rendered element tree".to_string());
    }
    let first_row_key = format!(
        "row-{}-{}",
        rt.state.rows[0].account_id, rt.state.rows[0].thread_key
    );
    if rt.find(&first_row_key).is_none() {
        return Err(format!(
            "first virtualized row {first_row_key} not rendered"
        ));
    }
    let a11y = rt.accessibility_json().to_string();
    if !a11y.contains("Unified Inbox") {
        return Err("accessibility tree missing 'Unified Inbox'".to_string());
    }

    // Verify Reader open (Enter on The Normie Weekly), Shadow DOM + CSP default blocking,
    // `i` session unlock, `Shift+I` permanent sender allowlist, `Cmd+K` overlay unmounting
    // NativeView and accepting typing cleanly, and `Escape` close.
    if rt.state.rows[0].subject != "The Normie Weekly" {
        return Err(format!(
            "expected first seeded thread to be 'The Normie Weekly', got '{}'",
            rt.state.rows[0].subject
        ));
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.reader.is_none() {
        return Err("pressing Enter on selected Thread must open Reader".to_string());
    }
    if rt.find("reader-bar").is_none()
        || rt.find("reader-subject").is_none()
        || rt.find("images-bar").is_none()
        || rt.find("reader-webview").is_none()
    {
        return Err(
            "Reader view missing expected chrome, images-bar, or reader-webview".to_string(),
        );
    }
    if rt.native_views().len() != 1 {
        return Err(format!(
            "expected 1 NativeView when Reader is open, got {}",
            rt.native_views().len()
        ));
    }
    let snapshot_blocked = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot on open".to_string())?;
    if !snapshot_blocked.contains("img-src data:; font-src data:")
        || !snapshot_blocked.contains(r#"<template class="msg-html-template">"#)
        || snapshot_blocked.contains("<script")
        || snapshot_blocked.contains("tracker.example")
        || snapshot_blocked.contains("javascript:")
    {
        return Err("Reader HTML snapshot failed default CSP / sanitization check".to_string());
    }

    // `i` unlocks remote images for active Thread and reloads CSP.
    send_text(&mut rt, "i");
    if rt.find("images-bar").is_some() {
        return Err("images-bar should hide after pressing 'i'".to_string());
    }
    let snapshot_after_i = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot after 'i'".to_string())?;
    if !snapshot_after_i.contains("img-src data: https: http:")
        || !snapshot_after_i.contains("tracker.example")
    {
        return Err("Reader HTML snapshot did not unlock remote images on 'i'".to_string());
    }

    // Move to next Thread with `j` and back to `The Normie Weekly` with `k`, then `Shift+I`.
    send_text(&mut rt, "j");
    if rt.state.selected != 1 {
        return Err("pressing 'j' inside Reader must advance to next Thread".to_string());
    }
    send_text(&mut rt, "k");
    if rt.state.selected != 0 || rt.find("images-bar").is_none() {
        return Err(
            "pressing 'k' back to The Normie Weekly must restore blocked images-bar".to_string(),
        );
    }
    rt.key(KeyEvent {
        key: Key::Text("I".to_string()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .store
        .is_image_sender_allowed("weekly@example.com")
        .map_err(|e| format!("query image_senders: {e}"))?
    {
        return Err("Shift+I must persist sender in image_senders SQLite table".to_string());
    }
    if rt.find("images-bar").is_some() {
        return Err("images-bar should hide after Shift+I permanent sender allow".to_string());
    }

    // `Cmd+K` opens Command Palette modal above Reader, unmounting NativeView so typing works cleanly.
    rt.key(KeyEvent {
        key: Key::Text("k".to_string()),
        mods: Mods {
            cmd: true,
            logo: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    if !rt.state.palette_open
        || rt.find("command-palette").is_none()
        || rt.find("palette-input").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("Cmd+K above Reader must open palette and unmount NativeView".to_string());
    }
    send_text(&mut rt, "d");
    send_text(&mut rt, "o");
    if rt.state.palette_query.text != "do" {
        return Err(format!(
            "typing into palette above Reader failed, got '{}'",
            rt.state.palette_query.text
        ));
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.palette_open || rt.native_views().len() != 1 {
        return Err("Escape must close palette and restore Reader NativeView".to_string());
    }

    // Escape closes Reader back to Unified Inbox.
    send_key(&mut rt, Key::Escape);
    if rt.state.reader.is_some() || rt.find("inbox-scroll").is_none() {
        return Err("Escape inside Reader must return to Unified Inbox".to_string());
    }

    // Verify j / k / Up / Down navigation.
    if rt.state.selected != 0 {
        return Err("initial selection must be 0".to_string());
    }
    send_text(&mut rt, "j");
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after 'j', got {}",
            rt.state.selected
        ));
    }
    send_text(&mut rt, "j");
    if rt.state.selected != 2 {
        return Err(format!(
            "expected selected=2 after second 'j', got {}",
            rt.state.selected
        ));
    }
    send_text(&mut rt, "k");
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after 'k', got {}",
            rt.state.selected
        ));
    }
    send_key(&mut rt, Key::Down);
    if rt.state.selected != 2 {
        return Err(format!(
            "expected selected=2 after Down, got {}",
            rt.state.selected
        ));
    }
    send_key(&mut rt, Key::Up);
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after Up, got {}",
            rt.state.selected
        ));
    }

    // Verify marking selected Thread Done removes it from UI and persists in SQLite.
    let count_before = rt.state.rows.len();
    send_text(&mut rt, "e");
    if rt.state.rows.len() != count_before - 1 {
        return Err("pressing 'e' must remove the Done thread from Unified Inbox".to_string());
    }
    if rt
        .state
        .rows
        .iter()
        .any(|r| r.account_id == second_account_id && r.thread_key == second_thread_key)
    {
        return Err("Done thread still present in NormieApp state".to_string());
    }

    // Drop Runtime (and its Store) so we can verify persistence on a fresh open + --tree run.
    drop(rt);

    let reopened = Store::open(&tmp.db).map_err(|e| format!("reopen smoke store: {e}"))?;
    let persisted = reopened
        .unified_inbox(100)
        .map_err(|e| format!("query reopened store: {e}"))?;
    if persisted
        .iter()
        .any(|r| r.account_id == second_account_id && r.thread_key == second_thread_key)
    {
        return Err("Done thread was not persisted as archived in SQLite".to_string());
    }

    // Exercise Rune's full headless CLI pipeline (`App::try_run` with `--tree`).
    let tree_path = tmp.dir.join("tree.json");
    let tree_arg = tree_path
        .to_str()
        .ok_or_else(|| "non-utf8 temp path".to_string())?
        .to_string();

    App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(reopened, Appearance::default(), ColorMode::System)
                .expect("load NormieApp for --tree")
        })
        .args([
            "--tree".to_string(),
            tree_arg,
            "--scale".to_string(),
            "1".to_string(),
        ])
        .try_run()?;

    let tree_json =
        std::fs::read_to_string(&tree_path).map_err(|e| format!("read tree.json: {e}"))?;
    if !tree_json.contains("top-bar") || !tree_json.contains("inbox-scroll") {
        return Err("tree.json missing expected Unified Inbox nodes".to_string());
    }

    Ok(())
}
