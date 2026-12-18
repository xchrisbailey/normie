use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::dispatch_command;
use normie_app::ui::settings::SettingsTab;
use normie_core::config::{Appearance, ColorMode, ColumnWidth};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::splits::{SplitEntry, StringOrList, load_splits_file};
use normie_core::store::Store;
#[cfg(target_os = "macos")]
use normie_core::watcher::WatchEvent;
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
    splits_path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-splits-test-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");
        let splits_path = dir.join("splits.json");
        Self {
            dir,
            db,
            splits_path,
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn seed_two_accounts() -> (TempDir, Store, Vec<Account>) {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            account_id: "fake:work@acme.com",
            email: "work@acme.com",
            message_count: 12,
            now_ms: Some(1_700_000_000_000),
        },
    )
    .unwrap();

    // Add a second Account with VIP + known + newsletter threads.
    store
        .with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO accounts(id, kind, email) VALUES ('fake:home@icloud.com', 'fake', 'home@icloud.com')",
                [],
            )?;
            // Mark Ada as VIP and Grace as known contact.
            tx.execute(
                "INSERT OR IGNORE INTO vip(address) VALUES ('ada@example.com')",
                [],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO contacts(address, name, sent_count, last_at) VALUES ('grace@example.com', 'Grace Hopper', 3, 1700000000000)",
                [],
            )?;
            // Insert 2 threads for second account: one VIP unread, one regular read.
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('fake:home@icloud.com', 'h-1', 'Home VIP', 'Ada Lovelace', 1700000002000, 'VIP ping', 1, 1, 1, 0, 0, 'ada@example.com', '[\"Travel\"]')",
                [],
            )?;
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('fake:home@icloud.com', 'h-2', 'Home Receipt', 'Store', 1700000001500, 'Your receipt', 0, 1, 1, 0, 0, 'shop@store.test', '[\"Receipts\"]')",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();

    let accounts = vec![
        Account {
            id: "fake:work@acme.com".to_string(),
            kind: AccountKind::Fake,
            email: "work@acme.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
        Account {
            id: "fake:home@icloud.com".to_string(),
            kind: AccountKind::Fake,
            email: "home@icloud.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
    ];
    (tmp, store, accounts)
}

fn text_ev(ch: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
    }
}

fn key_ev(key: Key, shift: bool) -> KeyEvent {
    KeyEvent {
        key,
        mods: Mods {
            shift,
            ..Mods::default()
        },
    }
}

#[test]
fn split_navigation_account_filter_hot_reload_and_crud_work_through_app_seam() {
    let (tmp, store, accounts) = seed_two_accounts();
    let mut app = NormieApp::with_config(
        store,
        Vec::new(),
        Appearance::default(),
        ColorMode::Dark,
        "normie".to_string(),
        None,
        tmp.dir.join("themes"),
    )
    .unwrap()
    .with_accounts(accounts)
    .with_splits_path(tmp.splits_path.clone());

    assert_eq!(app.active_split_id, "inbox");
    let total_inbox = app.rows.len();
    assert!(total_inbox >= 6);

    // Cycle splits with ']' and '[' and Tab / Shift-Tab.
    assert!(app.handle_key(&text_ev("]"), None));
    assert_eq!(app.active_split_id, "important");
    let important_count = app.rows.len();
    assert!(important_count > 0 && important_count < total_inbox);

    assert!(app.handle_key(&key_ev(Key::Tab, false), None));
    assert_eq!(app.active_split_id, "other");

    assert!(app.handle_key(&text_ev("["), None));
    assert_eq!(app.active_split_id, "important");

    assert!(app.handle_key(&key_ev(Key::Tab, true), None));
    assert_eq!(app.active_split_id, "inbox");

    // Account filter via '2' narrows to second account and updates Split unread counts immediately.
    assert!(app.handle_key(&text_ev("2"), None));
    assert_eq!(app.account_filter.as_deref(), Some("fake:home@icloud.com"));
    assert_eq!(app.rows.len(), 2);
    let summaries = app.split_summaries();
    assert_eq!(summaries.get("inbox").map(|s| s.unread_count), Some(1));
    assert_eq!(summaries.get("newsletters").map(|s| s.count), Some(0));

    // '0' restores All Accounts.
    assert!(app.handle_key(&text_ev("0"), None));
    assert_eq!(app.account_filter, None);
    assert_eq!(app.rows.len(), total_inbox);
    assert!(
        app.split_summaries()
            .get("newsletters")
            .is_some_and(|s| s.count >= 1)
    );

    // Command dispatch works for split.next / split.prev / go.inbox.
    assert!(dispatch_command(&mut app, "split.next", None));
    assert_eq!(app.active_split_id, "important");
    assert!(dispatch_command(&mut app, "go.inbox", None));
    assert_eq!(app.active_split_id, "inbox");

    // CRUD: create, update, move, delete persist to splits.json and update app.splits live.
    app.create_split(SplitEntry {
        id: "travel".to_string(),
        name: Some("Travel".to_string()),
        notify: Some(true),
        from: None,
        account: None,
        label: Some(StringOrList::One("Travel".to_string())),
        newsletter: None,
        vip: None,
    })
    .unwrap();
    assert!(app.splits.iter().any(|s| s.id == "travel"));
    assert!(app.open_split("travel", None));
    assert!(app.rows.iter().any(|r| r.thread_key == "h-1"));

    // Move "travel" up one slot and persist.
    let idx_before = app
        .split_entries
        .iter()
        .position(|e| e.id == "travel")
        .unwrap();
    assert!(app.move_split("travel", -1));
    let idx_after = app
        .split_entries
        .iter()
        .position(|e| e.id == "travel")
        .unwrap();
    assert_eq!(idx_after, idx_before - 1);

    let on_disk = load_splits_file(&tmp.splits_path, &app.split_accounts());
    assert!(on_disk.splits.iter().any(|s| s.id == "travel"));

    // Update "travel" -> "Trips".
    app.update_split(
        "travel",
        SplitEntry {
            id: "travel".to_string(),
            name: Some("Trips".to_string()),
            notify: Some(false),
            from: None,
            account: None,
            label: Some(StringOrList::One("Travel".to_string())),
            newsletter: None,
            vip: None,
        },
    )
    .unwrap();
    assert_eq!(
        app.splits.iter().find(|s| s.id == "travel").unwrap().name,
        "Trips"
    );

    // Hot-reload via WatchEvent::SplitsChanged picks up external splits.json edits.
    std::fs::write(
        &tmp.splits_path,
        r#"[{"id":"receipts","name":"Receipts","label":"Receipts"}]"#,
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    assert!(app.apply_watch_events(&[WatchEvent::SplitsChanged], None));
    #[cfg(not(target_os = "macos"))]
    app.reload_splits_from_path(&tmp.splits_path);
    assert!(app.splits.iter().any(|s| s.id == "receipts"));
    // Removed active split "travel" falls back cleanly to "inbox".
    assert_eq!(app.active_split_id, "inbox");

    // Delete "receipts".
    assert!(app.delete_split("receipts"));
    assert!(!app.splits.iter().any(|s| s.id == "receipts"));
}

#[test]
fn headless_ui_renders_split_tabs_overflow_more_menu_and_account_filter_bar() {
    let (tmp, store, accounts) = seed_two_accounts();
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let splits_path = tmp.splits_path.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .unwrap()
            .with_accounts(accounts)
            .with_splits_path(splits_path)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Split tabs and Account filter bar are visible.
    assert!(rt.find("split-tab-inbox").is_some());
    assert!(rt.find("split-tab-important").is_some());
    assert!(rt.find("account-filter-bar").is_some());
    assert!(rt.find("account-filter-all").is_some());
    assert!(rt.find("account-filter-fake:work@acme.com").is_some());
    assert!(rt.find("account-filter-fake:home@icloud.com").is_some());

    // Clicking Important tab switches active Split and updates Unified Inbox rows.
    let all_count = rt.state.rows.len();
    rt.try_click("split-tab-important").unwrap();
    assert_eq!(rt.state.active_split_id, "important");
    assert!(rt.state.rows.len() < all_count);

    // Clicking Home Account pill narrows both Unified Inbox and Split counts.
    rt.try_click("account-filter-fake:home@icloud.com").unwrap();
    assert_eq!(
        rt.state.account_filter.as_deref(),
        Some("fake:home@icloud.com")
    );
    assert_eq!(rt.state.rows.len(), 1); // Home has 1 Important (Ada VIP) thread.
    let a11y = rt.accessibility_json().to_string();
    assert!(a11y.contains("1 unread"));

    // Reset Account filter to All and Split to Inbox.
    rt.try_click("account-filter-all").unwrap();
    rt.try_click("split-tab-inbox").unwrap();
    assert_eq!(rt.state.rows.len(), all_count);

    // Narrow viewport triggers tab-fit overflow into More menu while keeping active Split visible.
    rt.set_viewport((460.0, 820.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("split-more-btn").is_some(),
        "expected More button at narrow 460px width"
    );

    rt.try_click("split-more-btn").unwrap();
    assert!(rt.find("split-more-menu").is_some());
    assert!(rt.find("split-more-item-snoozed").is_some());

    // Selecting Snoozed from More places it in the visible tab bar and closes More menu.
    rt.try_click("split-more-item-snoozed").unwrap();
    assert_eq!(rt.state.active_split_id, "snoozed");
    assert!(rt.find("split-more-menu").is_none());
    assert!(rt.find("split-tab-snoozed").is_some());
}

fn send_type(rt: &mut rune::Runtime<NormieApp>, s: &str) {
    for ch in s.chars() {
        let buf = ch.to_string();
        rt.key(KeyEvent {
            key: Key::Text(buf),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn settings_splits_tab_creates_edits_reorders_and_deletes_splits_live() {
    let (tmp, store, accounts) = seed_two_accounts();
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let splits_path = tmp.splits_path.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .unwrap()
            .with_accounts(accounts)
            .with_splits_path(splits_path)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Open Settings and navigate to the Splits tab.
    rt.try_click("settings-open-btn").unwrap();
    assert!(rt.state.settings_open);
    rt.try_click("settings-tab-splits").unwrap();
    assert_eq!(rt.state.settings_tab, SettingsTab::Splits);
    assert!(rt.find("split-row-important").is_some());

    // Create a custom "Receipts" Split matching label "Receipts".
    rt.try_click("split-new-btn").unwrap();
    rt.try_click("split-form-name").unwrap();
    send_type(&mut rt, "Receipts");
    rt.try_click("split-form-label").unwrap();
    send_type(&mut rt, "Receipts");
    rt.try_click("split-form-notify").unwrap();
    rt.try_click("split-form-save").unwrap();
    rt.scroll_to_top();
    rt.frame(1.0 / 60.0);

    assert!(rt.find("split-row-receipts").is_some());
    assert!(
        rt.state
            .splits
            .iter()
            .any(|s| s.id == "receipts" && s.notify)
    );

    // Reorder "receipts" up one slot and verify persistence in splits.json.
    let before_idx = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .unwrap();
    rt.try_click("split-up-receipts").unwrap();
    let after_idx = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .unwrap();
    assert_eq!(after_idx, before_idx - 1);

    let persisted = load_splits_file(&tmp.splits_path, &rt.state.split_accounts());
    assert_eq!(
        persisted.entries.iter().position(|e| e.id == "receipts"),
        Some(after_idx)
    );

    // Edit "receipts" -> rename to "Bills".
    rt.try_click("split-edit-receipts").unwrap();
    rt.try_click("split-form-name").unwrap();
    // Clear existing text via Backspace and type "Bills".
    for _ in 0..8 {
        rt.key(KeyEvent {
            key: Key::Backspace,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    send_type(&mut rt, "Bills");
    rt.try_click("split-form-save").unwrap();
    assert_eq!(
        rt.state
            .splits
            .iter()
            .find(|s| s.id == "receipts")
            .unwrap()
            .name,
        "Bills"
    );

    // Close Settings and verify the live Split tab bar shows "Bills" and filters rows.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.settings_open);
    if rt.find("split-tab-receipts").is_some() {
        rt.try_click("split-tab-receipts").unwrap();
    } else {
        rt.try_click("split-more-btn").unwrap();
        rt.frame(1.0 / 60.0);
        rt.try_click("split-more-item-receipts").unwrap();
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active_split_id, "receipts");
    assert!(rt.state.rows.iter().any(|r| r.thread_key == "h-2"));
    assert!(rt.state.rows.iter().all(|r| {
        r.tags
            .labels
            .iter()
            .any(|l| l.eq_ignore_ascii_case("receipts"))
    }));

    // Reopen Settings -> Splits and delete "receipts".
    rt.try_click("settings-open-btn").unwrap();
    rt.try_click("settings-tab-splits").unwrap();
    rt.try_click("split-delete-receipts").unwrap();
    assert!(rt.find("split-row-receipts").is_none());
    assert!(!rt.state.splits.iter().any(|s| s.id == "receipts"));
    assert_eq!(rt.state.active_split_id, "inbox");
}

/// The window is full-size-content on macOS, so the traffic lights sit over the top-left of the
/// content. Each top bar starts its first control past them (`Cx::titlebar_inset`, which a
/// headless run reports for the default chrome) and drags the window like a titlebar.
#[test]
fn top_bars_keep_their_first_control_clear_of_the_traffic_lights() {
    let (tmp, store, accounts) = seed_two_accounts();
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let splits_path = tmp.splits_path.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .unwrap()
            .with_accounts(accounts)
            .with_splits_path(splits_path)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let lights = rune::Chrome::DEFAULT.titlebar_inset();
    assert!(
        lights > 0.0,
        "headless runs report macOS traffic lights over the content"
    );
    let left = |rt: &rune::Runtime<NormieApp>, key: &str| {
        rt.presented(key)
            .map(|(r, _)| r[0])
            .unwrap_or_else(|| panic!("{key} isn't shown"))
    };

    let tab = left(&rt, "split-tab-inbox");
    assert!(
        tab >= lights,
        "Inbox tab starts at {tab}, under the traffic lights (to {lights})"
    );

    rt.key(key_ev(Key::Enter, false));
    rt.frame(0.1);
    assert!(rt.state.reader.is_some(), "Enter opens the reader");
    let back = left(&rt, "reader-back");
    assert!(
        back >= lights,
        "reader Back starts at {back}, under the traffic lights (to {lights})"
    );
    rt.key(key_ev(Key::Escape, false));
    rt.frame(0.2);

    rt.try_click("settings-open-btn").unwrap();
    rt.frame(0.3);
    assert!(rt.state.settings_open);
    let close = left(&rt, "settings-close-btn");
    assert!(
        close >= lights,
        "Settings Back starts at {close}, under the traffic lights (to {lights})"
    );
}

#[test]
fn zen_column_tracks_appearance_width_and_clears_top_drag_band_with_header_icons() {
    let (tmp, store, accounts) = seed_two_accounts();
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    let splits_path = tmp.splits_path.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .unwrap()
            .with_accounts(accounts)
            .with_splits_path(splits_path)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Standard width = 720px centered inside 1280px window -> x ~= 280.0
    let (inbox_rect, _) = rt.presented("inbox-scroll").unwrap();
    assert!((inbox_rect[2] - 720.0).abs() < 1.0, "got {}", inbox_rect[2]);
    assert!(
        (inbox_rect[0] - 280.0).abs() < 2.0,
        "expected centered x~280, got {}",
        inbox_rect[0]
    );

    // Narrow = 600px centered -> x ~= 340.0
    rt.state.appearance.width = ColumnWidth::Narrow;
    rt.state.version = rt.state.version.wrapping_add(1);
    rt.invalidate();
    rt.frame(0.05);
    let (narrow_rect, _) = rt.presented("inbox-scroll").unwrap();
    assert!(
        (narrow_rect[2] - 600.0).abs() < 1.0,
        "got {}",
        narrow_rect[2]
    );
    assert!(
        (narrow_rect[0] - 340.0).abs() < 2.0,
        "got {}",
        narrow_rect[0]
    );

    // Wide = 900px centered -> x ~= 190.0
    rt.state.appearance.width = ColumnWidth::Wide;
    rt.state.version = rt.state.version.wrapping_add(1);
    rt.invalidate();
    rt.frame(0.1);
    let (wide_rect, _) = rt.presented("inbox-scroll").unwrap();
    assert!((wide_rect[2] - 900.0).abs() < 1.0, "got {}", wide_rect[2]);
    assert!((wide_rect[0] - 190.0).abs() < 2.0, "got {}", wide_rect[0]);

    // Header tool icon buttons exist and work
    for key in [
        "tool-inbox-btn",
        "tool-search-btn",
        "tool-compose-btn",
        "settings-open-btn",
    ] {
        assert!(rt.find(key).is_some(), "missing header icon button {key}");
    }
    let (tab_rect, _) = rt.presented("split-tab-inbox").unwrap();
    assert!(
        tab_rect[1] >= 40.0,
        "Split tab top {} should clear 40px macOS drag band",
        tab_rect[1]
    );

    rt.try_click("tool-search-btn").unwrap();
    rt.frame(0.15);
    assert!(rt.state.search.open, "search icon button opens search");
    rt.key(key_ev(Key::Escape, false));
    rt.frame(0.2);

    rt.try_click("tool-compose-btn").unwrap();
    rt.frame(0.25);
    assert!(rt.state.composer.is_some(), "compose icon opens composer");
}
