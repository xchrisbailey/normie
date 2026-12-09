//! Extensible `rune-headless` smoke suite verifying fonts, virtualized `Unified Inbox`,
//! `j`/`k` navigation, `Done` persistence, Appearance/Themes, Command Palette, and `--tree`.

use crate::app::{NormieApp, app_spec};
use crate::commands::configure_app_menus;
use crate::credentials::RuneCredentialStore;
use crate::ui::palette;
use normie_core::config::{Appearance, ColorMode, load_settings_or_default};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::{DEFAULT_ACTIONS, merge_keymap};
use normie_core::splits::load_splits_file;
use normie_core::store::{MAX_REJECTIONS, Store};
use normie_core::themes::ThemeType;
use normie_sync::sync_engine::{AccountSyncStatus, ChangeRollbackNotice};
use rune::{App, Env, Family, Key, KeyEvent, Mods, TextStyle};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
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

fn send_cmd(rt: &mut rune::Runtime<NormieApp>, ch: char) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn send_shift_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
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

    // Add a second Account so per-Account Splits, Account filter bar, and unread counts are exercised.
    const WORK_ACCOUNT_ID: &str = "fake:work@acme.com";
    let work_account_id = WORK_ACCOUNT_ID;
    store
        .with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO accounts(id, kind, email) VALUES (?1, 'fake', 'work@acme.com')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO vip(address) VALUES ('ceo@acme.com')",
                [],
            )?;
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, 'w-1', 'Board update', 'CEO', 1699990000000, 'Please review', 1, 1, 1, 0, 0, 'ceo@acme.com', '[]')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, 'w-2', 'Cloud invoice', 'Billing', 1699989000000, 'Receipt attached', 0, 1, 1, 0, 0, 'billing@cloud.test', '[\"Receipts\"]')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.commit()?;
            Ok(())
        })
        .map_err(|e| format!("seed second smoke account: {e}"))?;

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
    let settings_path = tmp.dir.join("settings.json");
    let splits_path = tmp.dir.join("splits.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create smoke themes dir: {e}"))?;
    let init_settings_path = settings_path.clone();
    let init_splits_path = splits_path.clone();
    let init_themes_dir = themes_dir.clone();

    let fake_account_id = "fake:me@example.com";
    let cred_store = Arc::new(RuneCredentialStore::memory());
    let cred_store_check = Arc::clone(&cred_store);

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            let mut errors = BTreeMap::new();
            errors.insert(
                fake_account_id.to_string(),
                "Sign-in expired or migration failed".to_string(),
            );
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(init_settings_path),
                init_themes_dir,
            )
            .expect("load NormieApp from seeded store")
            .with_accounts(vec![
                Account {
                    id: fake_account_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::NeedsSignIn,
                    identities: Vec::new(),
                },
                Account {
                    id: work_account_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "work@acme.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
            ])
            .with_splits_path(init_splits_path)
            .with_sign_in_errors(errors)
            .with_credential_store(cred_store)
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
    if rt.find("top-bar").is_none()
        || rt.find("inbox-scroll").is_none()
        || rt.find("sync-badge").is_none()
    {
        return Err(
            "missing top-bar, sync-badge, or inbox-scroll in rendered element tree".to_string(),
        );
    }

    // Verify quiet sync-badge reflects Syncing, Error, and Idle states cleanly.
    rt.state
        .set_sync_status(fake_account_id, AccountSyncStatus::Syncing);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Syncing")
    {
        return Err("sync-badge did not reflect Syncing state".to_string());
    }
    rt.state.set_sync_status(
        fake_account_id,
        AccountSyncStatus::Error("network timeout".to_string()),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Error (network timeout)")
    {
        return Err("sync-badge did not reflect Error state".to_string());
    }
    rt.state
        .set_sync_status(fake_account_id, AccountSyncStatus::Idle);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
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

    // Verify fake-Account needs-sign-in banner and retry affordance in rune-headless.
    let retry_key = format!("retry-sign-in-{fake_account_id}");
    if rt.find("needs-sign-in-banner").is_none() || rt.find(&retry_key).is_none() {
        return Err("missing needs-sign-in-banner or retry button for fake Account".to_string());
    }
    if !a11y.contains("Sign in again") {
        return Err("accessibility tree missing 'Sign in again' retry affordance".to_string());
    }
    rt.click(&retry_key);
    if rt.state.accounts[0].status != AccountStatus::Connected {
        return Err("clicking fake-Account retry must transition status to Connected".to_string());
    }
    if rt.find("needs-sign-in-banner").is_some() {
        return Err("needs-sign-in-banner should disappear after successful retry".to_string());
    }
    if cred_store_check
        .read(&account_service_name(fake_account_id))
        .map_err(|e| format!("read retried credential: {e}"))?
        .is_none()
    {
        return Err("retried fake Account did not persist credential".to_string());
    }

    // Verify Reader open (Enter on The Normie Weekly), Shadow DOM + CSP default blocking,
    // `i` session unlock, `Shift+I` permanent sender allowlist, `Cmd+K` Palette + `?` KeyHelp
    // overlays unmounting NativeView cleanly above Reader, and `Escape` close.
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
    send_shift_text(&mut rt, "I");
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

    // `Cmd+K` opens central Command Palette modal above Reader, unmounting NativeView so typing works cleanly.
    send_cmd(&mut rt, 'k');
    if !rt.state.palette.open
        || rt.find("palette-modal").is_none()
        || rt.find("palette-input").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("Cmd+K above Reader must open palette and unmount NativeView".to_string());
    }
    send_text(&mut rt, "b");
    send_text(&mut rt, "a");
    if rt.state.palette.query.text != "ba" {
        return Err(format!(
            "typing into central palette above Reader failed, got '{}'",
            rt.state.palette.query.text
        ));
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.palette.open || rt.native_views().len() != 1 {
        return Err("Escape must close palette and restore Reader NativeView".to_string());
    }

    // `?` Key Help overlay above Reader also unmounts NativeView and restores it on Escape.
    send_shift_text(&mut rt, "?");
    if !rt.state.key_help_open
        || rt.find("key-help-modal").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("'?' above Reader must open Key Help and unmount NativeView".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.key_help_open || rt.native_views().len() != 1 {
        return Err("Escape must close Key Help and restore Reader NativeView".to_string());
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

    // Verify Star (`s`), Read/Unread (`u`), Mute (`m`), Delete (`#`), Undo (`z`), and rollback toast visibility.
    let triage_row = rt.state.rows[rt.state.selected].clone();
    let star_el_key = format!("star-{}-{}", triage_row.account_id, triage_row.thread_key);
    let was_starred = triage_row.starred;
    send_text(&mut rt, "s");
    if rt.state.rows[rt.state.selected].starred == was_starred {
        return Err("pressing 's' must toggle Starred state".to_string());
    }
    if !was_starred && rt.find(&star_el_key).is_none() {
        return Err("starring a Thread must render its Starred indicator".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows[rt.state.selected].starred != was_starred {
        return Err("pressing 'z' must undo Star toggle".to_string());
    }

    let was_unread = rt.state.rows[rt.state.selected].unread;
    send_text(&mut rt, "u");
    if rt.state.rows[rt.state.selected].unread == was_unread {
        return Err("pressing 'u' must toggle Read/Unread state".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows[rt.state.selected].unread != was_unread {
        return Err("pressing 'z' must undo Read/Unread toggle".to_string());
    }

    let rows_before_mute = rt.state.rows.len();
    send_text(&mut rt, "m");
    if rt.state.rows.len() != rows_before_mute - 1 {
        return Err("pressing 'm' must mute and remove Thread from Unified Inbox".to_string());
    }
    if !rt
        .state
        .store
        .is_thread_muted(&triage_row.account_id, &triage_row.thread_key)
        .map_err(|e| format!("query muted_threads: {e}"))?
    {
        return Err("pressing 'm' must persist muted_threads in SQLite".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows.len() != rows_before_mute
        || rt
            .state
            .store
            .is_thread_muted(&triage_row.account_id, &triage_row.thread_key)
            .map_err(|e| format!("query muted_threads after undo: {e}"))?
    {
        return Err("pressing 'z' must undo Mute locally and in SQLite".to_string());
    }

    send_shift_text(&mut rt, "#");
    if rt.state.rows.len() != rows_before_mute - 1 {
        return Err("pressing '#' must delete and remove Thread from Unified Inbox".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows.len() != rows_before_mute {
        return Err("pressing 'z' must undo held Delete and restore Thread".to_string());
    }

    // Exercise permanent server rejection rollback + visible toast notification.
    let rb_row = rt.state.rows[rt.state.selected].clone();
    send_text(&mut rt, "e");
    let pending_for_rb = rt
        .state
        .store
        .pending_changes(&rb_row.account_id, 1_800_000_000_000)
        .map_err(|e| format!("query pending_changes for rollback: {e}"))?;
    let rb_change_id = pending_for_rb
        .iter()
        .rfind(|c| c.thread_key == rb_row.thread_key)
        .map(|c| c.id)
        .ok_or_else(|| "missing pending change for rollback smoke step".to_string())?;
    for _ in 0..MAX_REJECTIONS {
        rt.state
            .store
            .change_failed(rb_change_id, "NO permanent rejection", true)
            .map_err(|e| format!("record change_failed: {e}"))?;
    }
    let rb = rt
        .state
        .store
        .rollback_change(rb_change_id)
        .map_err(|e| format!("rollback_change: {e}"))?
        .ok_or_else(|| "expected RollbackResult".to_string())?;
    rt.state.on_change_failed(&ChangeRollbackNotice {
        account_id: rb.account_id,
        thread_key: rb.thread_key,
        subject: rb.subject.clone(),
        error: "NO permanent rejection".to_string(),
    });
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if rt.state.rows.len() != rows_before_mute || rt.find("toasts-region").is_none() {
        return Err("permanent rejection rollback must restore Thread and show toast".to_string());
    }
    if !rt
        .accessibility_json()
        .to_string()
        .contains(&rb_row.subject)
    {
        return Err("rollback toast accessibility label missing Thread subject".to_string());
    }
    let close_toast_key = format!("toast-close-{}", rt.state.toasts[0].id);
    rt.try_click(&close_toast_key)
        .map_err(|e| format!("dismiss rollback toast: {e}"))?;
    if rt.find("toasts-region").is_some() {
        return Err("dismissing rollback toast must clear toasts-region".to_string());
    }
    // Restore selection back to index 1 so subsequent Done checks target fake:me@example.com rows.
    send_text(&mut rt, "k");

    // Verify Appearance settings, grouped Themes, diagonal split preview tiles, and 3-way Color Mode.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings button: {e}"))?;
    if !rt.state.settings_open || rt.find("settings-panel").is_none() {
        return Err("settings-panel did not open".to_string());
    }
    if rt.find("theme-preview-catppuccin").is_none() {
        return Err("missing diagonal split theme-preview-catppuccin tile".to_string());
    }
    rt.try_click("settings-mode-light")
        .map_err(|e| format!("click settings-mode-light: {e}"))?;
    rt.try_click("theme-tile-catppuccin")
        .map_err(|e| format!("click theme-tile-catppuccin: {e}"))?;
    if rt.state.active_theme(true).theme.id != "catppuccin-latte" {
        return Err(format!(
            "expected catppuccin-latte in Light mode, got {}",
            rt.state.active_theme(true).theme.id
        ));
    }
    // Single-look dark theme renders dark while preserving saved ColorMode::Light
    rt.try_click("theme-tile-dracula")
        .map_err(|e| format!("click theme-tile-dracula: {e}"))?;
    if rt.state.color_mode != ColorMode::Light
        || rt.state.active_theme(false).theme.theme_type != ThemeType::Dark
    {
        return Err(
            "single-look theme must render in its look without mutating saved ColorMode"
                .to_string(),
        );
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.settings_open {
        return Err("Escape must close Settings panel".to_string());
    }

    // Verify Cmd+K Command Palette open, fuzzy filter, arrow & j/k selection, Escape, and Enter execution.
    send_cmd(&mut rt, 'k');
    if !rt.state.palette.open || rt.find("palette-modal").is_none() {
        return Err("Cmd+K must open the Command Palette modal".to_string());
    }
    for ch in ["t", "h", "r", "e", "a", "d"] {
        send_text(&mut rt, ch);
    }
    if rt.state.palette.query.text != "thread" {
        return Err(format!(
            "expected palette query 'thread', got {:?}",
            rt.state.palette.query.text
        ));
    }
    if palette::filtered_items(&rt.state).len() < 2 {
        return Err("expected at least 2 matches for 'thread' in Command Palette".to_string());
    }
    send_key(&mut rt, Key::Down);
    if rt.state.palette.selected != 1 {
        return Err(format!(
            "expected palette selected=1 after Down, got {}",
            rt.state.palette.selected
        ));
    }
    send_key(&mut rt, Key::Up);
    if rt.state.palette.selected != 0 {
        return Err(format!(
            "expected palette selected=0 after Up, got {}",
            rt.state.palette.selected
        ));
    }
    // Tab moves focus to palette-list where j/k also move selection.
    send_key(&mut rt, Key::Tab);
    send_text(&mut rt, "j");
    if rt.state.palette.selected != 1 {
        return Err(format!(
            "expected palette selected=1 after Tab + 'j', got {}",
            rt.state.palette.selected
        ));
    }
    send_text(&mut rt, "k");
    if rt.state.palette.selected != 0 {
        return Err(format!(
            "expected palette selected=0 after 'k', got {}",
            rt.state.palette.selected
        ));
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.palette.open || rt.find("palette-modal").is_some() {
        return Err("Escape must dismiss the Command Palette".to_string());
    }

    // Reopen Command Palette with Cmd+K, filter to "done", and press Enter to mark Done.
    send_cmd(&mut rt, 'k');
    for ch in ["d", "o", "n", "e"] {
        send_text(&mut rt, ch);
    }
    if rt.find("palette-item-thread.done").is_none() {
        return Err("palette missing 'thread.done' when filtering for 'done'".to_string());
    }
    let count_before_palette = rt.state.rows.len();
    send_key(&mut rt, Key::Enter);
    if rt.state.palette.open || rt.find("palette-modal").is_some() {
        return Err("Enter must close Command Palette after running command".to_string());
    }
    if rt.state.rows.len() != count_before_palette - 1
        || rt.state.last_command.as_deref() != Some("thread.done")
    {
        return Err("Executing 'Mark Done' from Cmd+K did not mark thread Done".to_string());
    }

    // Verify '?' Key Help overlay opens, shows shortcuts, and closes with Escape.
    send_shift_text(&mut rt, "?");
    if !rt.state.key_help_open || rt.find("key-help-modal").is_none() {
        return Err("'?' must open the Key Help overlay".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.key_help_open || rt.find("key-help-modal").is_some() {
        return Err("Escape must dismiss the Key Help overlay".to_string());
    }

    // Verify dynamic keymap.json reload updates keybindings, Cmd+K shortcut, and '?' help sheet.
    let keymap_path = tmp.dir.join("keymap.json");
    std::fs::write(
        &keymap_path,
        r#"{"thread.done": "d", "palette.open": "Cmd-P"}"#,
    )
    .map_err(|e| format!("write smoke keymap.json: {e}"))?;
    rt.state.reload_keymap_from_path(&keymap_path);
    rt.frame(1.0 / 60.0);

    let count_before_rebind = rt.state.rows.len();
    send_text(&mut rt, "e");
    if rt.state.rows.len() != count_before_rebind {
        return Err(
            "old 'e' binding should not run thread.done after keymap.json reload".to_string(),
        );
    }
    send_text(&mut rt, "d");
    if rt.state.rows.len() != count_before_rebind - 1 {
        return Err("new 'd' binding from keymap.json must run thread.done".to_string());
    }

    // Rebound Cmd-P opens the Command Palette.
    send_cmd(&mut rt, 'p');
    if !rt.state.palette.open {
        return Err("rebound 'Cmd-P' must open the Command Palette".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // '?' Key Help overlay reflects custom 'D' and '⌘P' bindings.
    send_shift_text(&mut rt, "?");
    let help_a11y = rt.accessibility_json().to_string();
    if !help_a11y.contains("⌘P") {
        return Err("Key Help overlay did not reflect overridden '⌘P' binding".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Verify Split tabs, unread counts, Account filter bar, overflow fitting, and Settings Splits CRUD.
    if rt.find("split-tab-inbox").is_none() || rt.find("account-filter-bar").is_none() {
        return Err("missing split-tab-inbox or account-filter-bar".to_string());
    }
    let inbox_count = rt.state.rows.len();
    rt.try_click("split-tab-newsletters")
        .map_err(|e| format!("click split-tab-newsletters: {e}"))?;
    if rt.state.active_split_id != "newsletters" || rt.state.rows.len() >= inbox_count {
        return Err("clicking Newsletters Split tab must filter Unified Inbox".to_string());
    }
    send_text(&mut rt, "[");
    if rt.state.active_split_id != "other" {
        return Err(format!(
            "expected '[' to step back to 'other', got {}",
            rt.state.active_split_id
        ));
    }
    rt.try_click("split-tab-inbox")
        .map_err(|e| format!("click split-tab-inbox: {e}"))?;

    // Account filter bar narrows Unified Inbox and updates Split unread counts immediately.
    rt.try_click(&format!("account-filter-{work_account_id}"))
        .map_err(|e| format!("click account filter pill: {e}"))?;
    if rt.state.account_filter.as_deref() != Some(work_account_id) || rt.state.rows.len() != 2 {
        return Err(
            "Account filter pill must narrow Unified Inbox to the selected Account".to_string(),
        );
    }
    if rt
        .state
        .split_summaries()
        .get("inbox")
        .map(|s| s.unread_count)
        != Some(1)
    {
        return Err("Split unread count did not update when Account filter narrowed".to_string());
    }
    send_text(&mut rt, "0");
    if rt.state.account_filter.is_some() || rt.state.rows.len() != inbox_count {
        return Err("pressing '0' must restore All Accounts filter".to_string());
    }

    // Overflow fitting moves extra Split tabs into More when viewport narrows.
    rt.set_viewport((460.0, 820.0), 2.0);
    rt.frame(1.0 / 60.0);
    if rt.find("split-more-btn").is_none() {
        return Err("narrow viewport must show More Splits overflow button".to_string());
    }
    rt.set_viewport((1280.0, 820.0), 2.0);
    rt.frame(1.0 / 60.0);

    // Create and reorder a custom Split in Settings -> Splits and verify live tab bar update.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings for Splits: {e}"))?;
    rt.try_click("settings-tab-splits")
        .map_err(|e| format!("open Splits settings tab: {e}"))?;
    rt.try_click("split-form-name")
        .map_err(|e| format!("focus split-form-name: {e}"))?;
    for ch in ["R", "e", "c", "e", "i", "p", "t", "s"] {
        send_text(&mut rt, ch);
    }
    rt.try_click("split-form-label")
        .map_err(|e| format!("focus split-form-label: {e}"))?;
    for ch in ["R", "e", "c", "e", "i", "p", "t", "s"] {
        send_text(&mut rt, ch);
    }
    rt.try_click("split-form-save")
        .map_err(|e| format!("save new Split: {e}"))?;
    if rt.find("split-row-receipts").is_none() {
        return Err("created 'receipts' Split missing from Settings Splits list".to_string());
    }
    let idx_before = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .ok_or_else(|| "missing receipts entry".to_string())?;
    rt.try_click("split-up-receipts")
        .map_err(|e| format!("reorder receipts Split up: {e}"))?;
    let idx_after = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .ok_or_else(|| "missing receipts entry after move".to_string())?;
    if idx_after != idx_before - 1 {
        return Err("reordering Split up did not move entry".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.find("split-tab-receipts").is_none() {
        return Err("newly created Split tab must appear live in header tab bar".to_string());
    }

    let persisted_split_accounts = rt.state.split_accounts();

    // Drop Runtime (and its Store) so we can verify persistence on a fresh open + --tree / --script run.
    drop(rt);

    let persisted_splits = load_splits_file(&splits_path, &persisted_split_accounts);
    if !persisted_splits.splits.iter().any(|s| s.id == "receipts") {
        return Err("splits.json did not persist newly created 'receipts' Split".to_string());
    }

    let persisted_settings = load_settings_or_default(&settings_path);
    if persisted_settings.theme != "dracula" || persisted_settings.color_mode != ColorMode::Light {
        return Err(format!(
            "settings.json did not persist theme/color_mode across restart: {persisted_settings:?}"
        ));
    }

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

    // Exercise Rune's full headless CLI pipeline (`App::try_run` with `--script` + `--tree` + native menus).
    let tree_path = tmp.dir.join("tree.json");
    let tree_arg = tree_path
        .to_str()
        .ok_or_else(|| "non-utf8 temp path".to_string())?
        .to_string();
    let script_path = tmp.dir.join("script.json");
    std::fs::write(
        &script_path,
        serde_json::to_string(&json!([
            {"t": 0.02, "menu": "palette.open"}
        ]))
        .map_err(|e| format!("serialize smoke script: {e}"))?,
    )
    .map_err(|e| format!("write smoke script: {e}"))?;
    let script_arg = script_path
        .to_str()
        .ok_or_else(|| "non-utf8 script path".to_string())?
        .to_string();

    let actions = merge_keymap(DEFAULT_ACTIONS, None).actions;
    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    configure_app_menus(app, &actions)
        .init(move || {
            NormieApp::with_config(
                reopened,
                Vec::new(),
                persisted_settings.appearance,
                persisted_settings.color_mode,
                persisted_settings.theme,
                Some(settings_path),
                themes_dir,
            )
            .expect("load NormieApp for --tree")
            .with_app_handle(handle)
        })
        .args([
            "--script".to_string(),
            script_arg,
            "--tree".to_string(),
            tree_arg,
            "--scale".to_string(),
            "1".to_string(),
        ])
        .try_run()?;

    let tree_json =
        std::fs::read_to_string(&tree_path).map_err(|e| format!("read tree.json: {e}"))?;
    if !tree_json.contains("top-bar")
        || !tree_json.contains("inbox-scroll")
        || !tree_json.contains("palette-modal")
    {
        return Err(
            "tree.json missing expected Unified Inbox or Command Palette nodes".to_string(),
        );
    }

    Ok(())
}
