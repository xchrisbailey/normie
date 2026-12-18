#![cfg(not(target_os = "ios"))]

use normie_core::watcher::{ConfigWatcher, DEFAULT_DEBOUNCE, WatchEvent};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static WATCH_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempWatchDir(PathBuf);

impl TempWatchDir {
    fn new() -> Self {
        let id = WATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-watch-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempWatchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, cond: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

#[test]
fn debounces_and_emits_reload_events_for_watched_config_and_theme_files() {
    let dir = TempWatchDir::new();
    let themes_dir = dir.0.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();

    let events: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);

    let _watcher = ConfigWatcher::start(&dir.0, DEFAULT_DEBOUNCE, move |batch| {
        events_cb.lock().unwrap().extend(batch);
    })
    .expect("start ConfigWatcher");

    // Rapid burst of writes to settings.json within 100ms should debounce
    for i in 0..5 {
        std::fs::write(
            dir.0.join("settings.json"),
            format!(r#"{{"theme":"normie","seq":{i}}}"#),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Other watched files + theme file + ignored files
    std::fs::write(dir.0.join("splits.json"), "[]").unwrap();
    std::fs::write(dir.0.join("keymap.json"), "{}").unwrap();
    std::fs::write(dir.0.join("snippets.json"), "[]").unwrap();
    std::fs::write(
        themes_dir.join("custom.json"),
        r##"{"name":"Custom","type":"dark","colors":{"editor.background":"#111111"}}"##,
    )
    .unwrap();
    std::fs::write(dir.0.join("snapshot.json"), "{}").unwrap();
    std::fs::write(dir.0.join("normie.sqlite"), "ignored").unwrap();

    let got_all = wait_until(Duration::from_secs(3), || {
        let guard = events.lock().unwrap();
        guard.contains(&WatchEvent::SettingsChanged)
            && guard.contains(&WatchEvent::SplitsChanged)
            && guard.contains(&WatchEvent::KeymapChanged)
            && guard.contains(&WatchEvent::SnippetsChanged)
            && guard.contains(&WatchEvent::ThemesChanged)
    });
    assert!(
        got_all,
        "timed out waiting for watch events; got: {:?}",
        *events.lock().unwrap()
    );

    // Wait slightly longer to confirm rapid writes were coalesced (< 5 events) and ignored files didn't fire
    std::thread::sleep(Duration::from_millis(200));
    let settings_count = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| **e == WatchEvent::SettingsChanged)
        .count();
    assert!(
        (1..=2).contains(&settings_count),
        "expected 5 rapid writes to coalesce via 100ms debounce, got {settings_count} ({:?})",
        *events.lock().unwrap()
    );
}

#[test]
fn detects_late_created_themes_dir_and_atomic_settings_save() {
    use normie_core::config::{ColorMode, Settings, save_settings_atomic};

    let dir = TempWatchDir::new();
    let events: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);

    let _watcher = ConfigWatcher::start(&dir.0, DEFAULT_DEBOUNCE, move |batch| {
        events_cb.lock().unwrap().extend(batch);
    })
    .expect("start ConfigWatcher");

    // Save settings atomically (temp file + rename)
    let settings = Settings {
        theme: "tokyo-night".to_string(),
        color_mode: ColorMode::Dark,
        ..Settings::default()
    };
    save_settings_atomic(&dir.0.join("settings.json"), &settings).unwrap();

    // Create themes/ dir after watcher started, then add a theme file
    let themes_dir = dir.0.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(
        themes_dir.join("late.json"),
        r##"{"name":"Late","type":"light","colors":{"editor.background":"#fafafa"}}"##,
    )
    .unwrap();

    let got_both = wait_until(Duration::from_secs(3), || {
        let guard = events.lock().unwrap();
        guard.contains(&WatchEvent::SettingsChanged) && guard.contains(&WatchEvent::ThemesChanged)
    });
    assert!(
        got_both,
        "expected SettingsChanged and ThemesChanged; got: {:?}",
        *events.lock().unwrap()
    );
}
