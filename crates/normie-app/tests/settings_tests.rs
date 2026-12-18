use normie_app::app::{NormieApp, app_spec};
use normie_app::ui::settings::SettingsTab;
use normie_core::config::{
    Appearance, ColorMode, ColumnWidth, Density, FontChoice, FontFamily, load_settings_or_default,
};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::safe_storage::read_accounts_file;
use normie_core::store::Store;
use normie_core::themes::ThemeType;
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static APP_TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempAppDir {
    dir: PathBuf,
    db: PathBuf,
    settings_path: PathBuf,
    themes_dir: PathBuf,
}

impl TempAppDir {
    fn new() -> Self {
        let id = APP_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-settings-test-{}-{id}",
            std::process::id()
        ));
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let db = dir.join("normie-test.sqlite");
        let settings_path = dir.join("settings.json");
        Self {
            dir,
            db,
            settings_path,
            themes_dir,
        }
    }
}

impl Drop for TempAppDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn click_key(rt: &mut rune::Runtime<NormieApp>, key: &str) {
    rt.try_click(key)
        .unwrap_or_else(|e| panic!("failed to click '{key}': {e}"));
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

#[test]
fn settings_appearance_theme_color_mode_and_single_look_persistence() {
    let tmp = TempAppDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::System,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .expect("init NormieApp")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(!rt.state.settings_open);

    // Open Settings via top-bar button
    click_key(&mut rt, "settings-open-btn");
    assert!(rt.state.settings_open);
    assert_eq!(rt.state.settings_tab, SettingsTab::Appearance);
    assert!(rt.find("settings-panel").is_some());
    assert!(rt.find("theme-preview-catppuccin").is_some());

    // Switch Color Mode to Light
    click_key(&mut rt, "settings-mode-light");
    assert_eq!(rt.state.color_mode, ColorMode::Light);
    assert_eq!(
        rt.state.active_theme(false).theme.theme_type,
        ThemeType::Light
    );

    // Select paired Theme (Catppuccin) -> renders Latte (Light)
    click_key(&mut rt, "theme-tile-catppuccin");
    assert_eq!(rt.state.theme_id, "catppuccin");
    assert_eq!(rt.state.active_theme(false).theme.id, "catppuccin-latte");

    // Select single-look dark Theme (Dracula) while ColorMode is Light:
    // must render Dark look while preserving saved ColorMode::Light!
    click_key(&mut rt, "theme-tile-dracula");
    assert_eq!(rt.state.theme_id, "dracula");
    assert_eq!(rt.state.color_mode, ColorMode::Light);
    assert_eq!(rt.state.active_theme(false).theme.id, "dracula");
    assert_eq!(
        rt.state.active_theme(false).theme.theme_type,
        ThemeType::Dark
    );

    // Switch Typeface to Katagami, Font to Round, Density to Compact
    click_key(&mut rt, "settings-family-katagami");
    assert_eq!(rt.state.appearance.family, FontFamily::Katagami);
    click_key(&mut rt, "settings-font-round");
    assert_eq!(rt.state.appearance.font, FontChoice::Round);
    click_key(&mut rt, "settings-density-compact");
    assert_eq!(rt.state.appearance.density, Density::Compact);

    // Verify settings.json persisted atomically with preserved ColorMode::Light
    let persisted = load_settings_or_default(&tmp.settings_path);
    assert_eq!(persisted.theme, "dracula");
    assert_eq!(persisted.color_mode, ColorMode::Light);
    assert_eq!(persisted.appearance.family, FontFamily::Katagami);
    assert_eq!(persisted.appearance.font, FontChoice::Round);
    assert_eq!(persisted.appearance.density, Density::Compact);

    // Close Settings with Escape
    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.settings_open);
    assert!(rt.find("inbox-scroll").is_some());
}

#[test]
fn diagonal_split_preview_shape_draws_both_halves_for_paired_themes() {
    use normie_app::ui::settings::build_theme_preview_shape;
    use normie_app::ui::theme::ThemePalette;

    let light = ThemePalette::normie_light();
    let dark = ThemePalette::normie_dark();
    let single = build_theme_preview_shape(Some(&light), None, [156.0, 98.0]);
    let paired = build_theme_preview_shape(Some(&light), Some(&dark), [156.0, 98.0]);
    assert!(!single.is_empty());
    assert!(
        paired.ops.len() > single.ops.len(),
        "paired diagonal split should emit ops for both light and clipped dark halves"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn live_watcher_reloads_settings_and_user_themes_into_normie_app() {
    use normie_core::config::{Settings, save_settings_atomic};
    use normie_core::watcher::{ConfigWatcher, DEFAULT_DEBOUNCE, WatchEvent};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let tmp = TempAppDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let mut app = NormieApp::with_config(
        store,
        Vec::new(),
        Appearance::default(),
        ColorMode::System,
        "normie".to_string(),
        Some(tmp.settings_path.clone()),
        tmp.themes_dir.clone(),
    )
    .unwrap();

    let received: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let received_cb = Arc::clone(&received);
    let _watcher = ConfigWatcher::start(&tmp.dir, DEFAULT_DEBOUNCE, move |batch| {
        received_cb.lock().unwrap().extend(batch);
    })
    .unwrap();

    // Write a user theme file and update settings.json on disk
    std::fs::write(
        tmp.themes_dir.join("sunrise.json"),
        r##"{"name":"Sunrise","type":"light","colors":{"editor.background":"#fff8e7","editor.foreground":"#2c1f0e"}}"##,
    )
    .unwrap();
    save_settings_atomic(
        &tmp.settings_path,
        &Settings {
            theme: "sunrise".to_string(),
            color_mode: ColorMode::Dark,
            appearance: Appearance::default(),
            launch_at_login: None,
        },
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let batch: Vec<WatchEvent> = received.lock().unwrap().drain(..).collect();
        if !batch.is_empty() {
            app.apply_watch_events(&batch, None);
        }
        if app.theme_id == "sunrise" && app.theme_list.themes.iter().any(|t| t.id == "sunrise") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(app.theme_id, "sunrise");
    assert_eq!(app.color_mode, ColorMode::Dark);
    // Single-look light user theme renders light even when ColorMode is Dark
    assert_eq!(app.active_theme(true).theme.id, "sunrise");
    assert_eq!(app.active_theme(true).theme.theme_type, ThemeType::Light);
}

#[test]
fn settings_snippets_section_creates_edits_and_deletes_snippets() {
    use normie_core::snippets::load_snippets_file;

    let tmp = TempAppDir::new();
    let snippets_path = tmp.dir.join("snippets.json");
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let snippets_path_init = snippets_path.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .expect("init NormieApp")
            .with_snippets_path(snippets_path_init)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    click_key(&mut rt, "settings-open-btn");
    click_key(&mut rt, "settings-tab-mail");
    assert!(rt.find("settings-snippets-section").is_some());

    // Create a snippet
    click_key(&mut rt, "snippet-form-trigger");
    for ch in "thanks".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    click_key(&mut rt, "snippet-form-name");
    for ch in "Thank you".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    click_key(&mut rt, "snippet-form-text");
    for ch in "Thanks so much!".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    click_key(&mut rt, "snippet-form-save");
    assert!(rt.find("snippet-row-thanks").is_some());
    assert_eq!(rt.state.snippets.len(), 1);
    assert_eq!(load_snippets_file(&snippets_path).snippets.len(), 1);

    // Edit the snippet
    click_key(&mut rt, "snippet-edit-thanks");
    click_key(&mut rt, "snippet-form-text");
    rt.key(KeyEvent {
        key: Key::Text("!".to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "snippet-form-save");
    assert_eq!(rt.state.snippets[0].text, "Thanks so much!!");

    // Delete the snippet
    click_key(&mut rt, "snippet-delete-thanks");
    assert!(rt.find("snippet-row-thanks").is_none());
    assert!(rt.state.snippets.is_empty());
    assert!(load_snippets_file(&snippets_path).snippets.is_empty());
}

#[test]
fn settings_accounts_tab_creates_reorders_edits_removes_and_persists_identities() {
    let tmp = TempAppDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let accounts_path = tmp.dir.join("accounts.json");
    let accounts_path_init = accounts_path.clone();
    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .expect("init NormieApp")
            .with_accounts(vec![Account {
                id: "fake:me@example.com".to_string(),
                kind: AccountKind::Fake,
                email: "me@example.com".to_string(),
                status: AccountStatus::Connected,
                identities: Vec::new(),
            }])
            .with_accounts_path(accounts_path_init)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    click_key(&mut rt, "settings-open-btn");
    click_key(&mut rt, "settings-tab-accounts");
    assert_eq!(rt.state.settings_tab, SettingsTab::Accounts);
    assert!(rt.find("settings-account-fake:me@example.com").is_some());

    // Open Identities editor for the Account.
    click_key(&mut rt, "account-identities-btn-fake:me@example.com");
    assert!(rt.find("identity-editor").is_some());

    // Set display name on row 0 ("Primary")
    click_key(&mut rt, "identity-name-0");
    for ch in "Primary".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    // Add a second Identity and test validation error on bad email first.
    click_key(&mut rt, "identity-add-btn");
    click_key(&mut rt, "identity-address-1");
    for ch in "not-an-email".chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    click_key(&mut rt, "identity-save-btn");
    assert!(rt.find("identity-editor-error").is_some());

    // Replace invalid address with valid secondary address and make it Default.
    rt.state.identity_editor.as_mut().unwrap().rows[1].name = rune::TextEdit::new("Work Alias");
    rt.state.identity_editor.as_mut().unwrap().rows[1].address =
        rune::TextEdit::new("work@custom.example");
    rt.frame(1.0 / 60.0);

    click_key(&mut rt, "identity-default-1");
    click_key(&mut rt, "identity-save-btn");
    assert!(rt.find("identity-editor").is_none());

    // Verify in-memory Account identities + accounts.json persistence.
    let idents = &rt.state.accounts[0].identities;
    assert_eq!(idents.len(), 2);
    assert_eq!(idents[0].address, "work@custom.example");
    assert_eq!(idents[0].name.as_deref(), Some("Work Alias"));
    assert_eq!(idents[1].address, "me@example.com");
    assert_eq!(idents[1].name.as_deref(), Some("Primary"));

    let disk_records = read_accounts_file(&accounts_path).unwrap();
    assert_eq!(disk_records.len(), 1);
    assert_eq!(disk_records[0].identities.as_ref().unwrap().len(), 2);
    assert_eq!(
        disk_records[0].identities.as_ref().unwrap()[0].address,
        "work@custom.example"
    );

    // Close Settings and open blank Compose -> defaults From to the new default Identity!
    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.settings_open);
    rt.key(KeyEvent {
        key: Key::Text("c".to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let c = rt.state.composer.as_ref().expect("blank composer");
    assert_eq!(c.from.address, "work@custom.example");
    assert_eq!(c.from.name.as_deref(), Some("Work Alias"));
    send_key(&mut rt, Key::Escape);

    // Reopen Settings -> Accounts -> Identities…, edit name and remove second identity.
    click_key(&mut rt, "settings-open-btn");
    click_key(&mut rt, "settings-tab-accounts");
    click_key(&mut rt, "account-identities-btn-fake:me@example.com");
    rt.state.identity_editor.as_mut().unwrap().rows[0].name = rune::TextEdit::new("Work Updated");
    rt.frame(1.0 / 60.0);
    click_key(&mut rt, "identity-remove-1");
    click_key(&mut rt, "identity-save-btn");

    assert_eq!(rt.state.accounts[0].identities.len(), 1);
    assert_eq!(
        rt.state.accounts[0].identities[0].name.as_deref(),
        Some("Work Updated")
    );
    let disk_after = read_accounts_file(&accounts_path).unwrap();
    assert_eq!(disk_after[0].identities.as_ref().unwrap().len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn live_watcher_reloads_snippets_json_into_normie_app() {
    use normie_core::snippets::{Snippet, save_snippets_atomic};
    use normie_core::watcher::{ConfigWatcher, DEFAULT_DEBOUNCE, WatchEvent};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let tmp = TempAppDir::new();
    let snippets_path = tmp.dir.join("snippets.json");
    let store = Store::open(&tmp.db).unwrap();
    let mut app = NormieApp::with_config(
        store,
        Vec::new(),
        Appearance::default(),
        ColorMode::System,
        "normie".to_string(),
        Some(tmp.settings_path.clone()),
        tmp.themes_dir.clone(),
    )
    .unwrap()
    .with_snippets_path(snippets_path.clone());

    assert!(app.snippets.is_empty());

    let received: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let received_cb = Arc::clone(&received);
    let _watcher = ConfigWatcher::start(&tmp.dir, DEFAULT_DEBOUNCE, move |batch| {
        received_cb.lock().unwrap().extend(batch);
    })
    .unwrap();

    save_snippets_atomic(
        &snippets_path,
        &[Snippet {
            trigger: "thanks".to_string(),
            name: "Thanks".to_string(),
            text: "Thanks so much!".to_string(),
        }],
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let batch: Vec<WatchEvent> = received.lock().unwrap().drain(..).collect();
        if !batch.is_empty() {
            app.apply_watch_events(&batch, None);
        }
        if app.snippets.iter().any(|s| s.trigger == "thanks") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(app.snippets.len(), 1);
    assert_eq!(app.snippets[0].text, "Thanks so much!");
}

#[test]
fn settings_mail_and_splits_stack_cleanly_within_column_bounds() {
    let tmp = TempAppDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .unwrap()
            .with_accounts(vec![Account {
                id: "fake:me@example.com".to_string(),
                kind: AccountKind::Fake,
                email: "me@example.com".to_string(),
                status: AccountStatus::Connected,
                identities: Vec::new(),
            }])
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    click_key(&mut rt, "settings-open-btn");

    for width in [ColumnWidth::Standard, ColumnWidth::Narrow] {
        rt.state.appearance.width = width;
        rt.invalidate();

        for (tab_key, list_key, btn_key, form_key) in [
            (
                "settings-tab-mail",
                "settings-snippets-list",
                "snippet-new-btn",
                "settings-snippet-form",
            ),
            (
                "settings-tab-splits",
                "settings-splits-list",
                "split-new-btn",
                "settings-split-form",
            ),
        ] {
            click_key(&mut rt, tab_key);
            let (body, _) = rt.presented("settings-body").expect("settings-body");
            let (list, _) = rt.presented(list_key).expect(list_key);
            let (btn, _) = rt.presented(btn_key).expect(btn_key);
            let (form, _) = rt.presented(form_key).expect(form_key);

            for (name, r) in [(list_key, list), (btn_key, btn), (form_key, form)] {
                assert!(
                    r[0] >= body[0] - 0.5 && r[0] + r[2] <= body[0] + body[2] + 0.5,
                    "{width:?} {name} horizontally out of bounds: {r:?} vs body {body:?}"
                );
            }
            assert!(
                list[1] + list[3] <= form[1] + 0.5,
                "{width:?} {list_key} overlapped {form_key}: list_bottom={} > form_top={}",
                list[1] + list[3],
                form[1]
            );
            if tab_key == "settings-tab-splits" {
                assert!(
                    rt.scroll_max_f64("settings-scroll")
                        .is_some_and(|(_, max_y)| max_y > 0.0),
                    "{width:?} settings-scroll must have positive vertical scroll range on Splits"
                );
            }
        }
        click_key(&mut rt, "settings-tab-appearance");
        assert!(
            rt.scroll_max_f64("settings-scroll")
                .is_some_and(|(_, max_y)| max_y > 0.0),
            "{width:?} settings-scroll must have positive vertical scroll range on Appearance"
        );
    }
}
