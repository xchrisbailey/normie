//! Extensible `rune-headless` smoke suite verifying fonts, virtualized `Unified Inbox`,
//! `j`/`k` navigation, `Done` persistence, and headless `--tree` tooling.

use crate::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode, load_settings_or_default};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use normie_core::themes::ThemeType;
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
    let settings_path = tmp.dir.join("settings.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create smoke themes dir: {e}"))?;
    let init_settings_path = settings_path.clone();
    let init_themes_dir = themes_dir.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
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
        return Err("single-look theme must render in its look without mutating saved ColorMode".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.settings_open {
        return Err("Escape must close Settings panel".to_string());
    }

    // Drop Runtime (and its Store) so we can verify persistence on a fresh open + --tree run.
    drop(rt);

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

    // Exercise Rune's full headless CLI pipeline (`App::try_run` with `--tree`).
    let tree_path = tmp.dir.join("tree.json");
    let tree_arg = tree_path
        .to_str()
        .ok_or_else(|| "non-utf8 temp path".to_string())?
        .to_string();

    App::new(app_spec(placeholder_init))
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
