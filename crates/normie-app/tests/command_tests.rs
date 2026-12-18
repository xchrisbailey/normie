use normie_app::app::NormieApp;
#[cfg(target_os = "macos")]
use normie_app::commands::{build_menu_spec, shortcut_of_key};
use normie_app::commands::{dispatch_command, token_of_key_event};
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{Key, KeyEvent, Mods};
use serde_json::json;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempApp {
    app: NormieApp,
    dir: PathBuf,
}

impl Drop for TempApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn seeded_app() -> TempApp {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("normie-cmd-test-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let store = Store::open(dir.join("test.sqlite")).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");
    let app = NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
        .expect("init NormieApp");
    TempApp { app, dir }
}

fn text_ev(ch: &str, shift: bool, cmd: bool) -> KeyEvent {
    KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods {
            shift,
            cmd,
            ..Mods::default()
        },
    }
}

#[test]
fn maps_key_events_and_shortcuts_consistently() {
    assert_eq!(
        token_of_key_event(&text_ev("j", false, false)).as_deref(),
        Some("j")
    );
    assert_eq!(
        token_of_key_event(&text_ev("G", true, false)).as_deref(),
        Some("Shift-G")
    );
    assert_eq!(
        token_of_key_event(&KeyEvent {
            key: Key::Command('k'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            }
        })
        .as_deref(),
        Some("Cmd-K")
    );
    assert_eq!(
        token_of_key_event(&KeyEvent {
            key: Key::Command('n'),
            mods: Mods {
                cmd: true,
                shift: true,
                ..Mods::default()
            }
        })
        .as_deref(),
        Some("Cmd-Shift-N")
    );
    assert_eq!(
        token_of_key_event(&text_ev("?", true, false)).as_deref(),
        Some("?")
    );
    assert_eq!(
        token_of_key_event(&text_ev(" ", true, false)).as_deref(),
        Some("Shift-Space")
    );
    assert_eq!(
        token_of_key_event(&KeyEvent {
            key: Key::Down,
            mods: Mods::default()
        })
        .as_deref(),
        Some("ArrowDown")
    );

    #[cfg(target_os = "macos")]
    {
        assert!(shortcut_of_key("Cmd-K").is_some());
        assert!(shortcut_of_key("Cmd-Shift-N").is_some());
        assert!(shortcut_of_key("Cmd-,").is_some());
        assert!(shortcut_of_key("g i").is_none());
        assert!(shortcut_of_key("j").is_none());
    }
}

#[test]
fn dispatches_sequences_and_reloads_keymap_dynamically() {
    let mut tmp = seeded_app();
    let app = &mut tmp.app;
    let initial_count = app.rows.len();
    assert!(initial_count >= 5);

    // Move down twice, then "g g" returns to top (index 0).
    assert!(app.handle_key(&text_ev("j", false, false), None));
    assert!(app.handle_key(&text_ev("j", false, false), None));
    assert_eq!(app.selected, 2);

    assert!(app.handle_key(&text_ev("g", false, false), None));
    assert!(app.handle_key(&text_ev("g", false, false), None));
    assert_eq!(app.selected, 0);
    assert_eq!(app.last_command.as_deref(), Some("list.top"));

    // Direct dispatch path invokes the exact same command behavior.
    assert!(dispatch_command(app, "list.bottom", None));
    assert_eq!(app.selected, app.rows.len() - 1);
    assert_eq!(app.last_command.as_deref(), Some("list.bottom"));

    // Reload keymap overriding "thread.done" -> "d" and "palette.open" -> "Cmd-P".
    app.reload_keymap(Some(&json!({
        "thread.done": "d",
        "palette.open": "Cmd-P"
    })));

    // Old default "e" no longer runs thread.done.
    let before = app.rows.len();
    assert!(!app.handle_key(&text_ev("e", false, false), None));
    assert_eq!(app.rows.len(), before);

    // New key "d" marks selected thread Done.
    assert!(app.handle_key(&text_ev("d", false, false), None));
    assert_eq!(app.rows.len(), before - 1);
    assert_eq!(app.last_command.as_deref(), Some("thread.done"));

    // Menu spec reflects the updated "Cmd-P" binding for Command Palette.
    #[cfg(target_os = "macos")]
    {
        let spec = build_menu_spec(&app.actions);
        let palette_entry = spec
            .iter()
            .find(|item| item.id == "palette.open")
            .expect("palette menu item");
        assert_eq!(palette_entry.key_equivalent.as_deref(), Some("Cmd-P"));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_menu_items_dispatch_through_the_same_command_path_and_update_on_reload() {
    use normie_app::app::{NormieApp, app_spec};
    use normie_app::commands::configure_app_menus;
    use normie_core::keymap::{DEFAULT_ACTIONS, merge_keymap};
    use rune::App;

    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("normie-menu-test-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("menu.sqlite");
    let script_path = dir.join("menu_script.json");
    let tree_path = dir.join("menu_tree.json");

    let store = Store::open(&db_path).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");
    let initial_count = store.unified_inbox(100).unwrap().len();

    std::fs::write(
        &script_path,
        serde_json::to_string(&json!([
            {"t": 0.02, "menu": "thread.done"},
            {"t": 0.04, "menu": "help.keys"}
        ]))
        .unwrap(),
    )
    .unwrap();

    let default_actions = merge_keymap(DEFAULT_ACTIONS, None).actions;
    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let app = configure_app_menus(app, &default_actions)
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_app_handle(handle)
        })
        .args([
            "--script".to_string(),
            script_path.to_str().unwrap().to_string(),
            "--tree".to_string(),
            tree_path.to_str().unwrap().to_string(),
            "--scale".to_string(),
            "1".to_string(),
        ]);

    app.try_run()
        .expect("headless script run with native menus");

    // thread.done menu item marked the first thread Done in SQLite.
    let reopened = Store::open(&db_path).unwrap();
    let remaining = reopened.unified_inbox(100).unwrap().len();
    assert_eq!(remaining, initial_count - 1);

    // help.keys menu item opened the Key Help overlay visible in the final --tree dump.
    let tree_json = std::fs::read_to_string(&tree_path).unwrap();
    assert!(
        tree_json.contains("key-help-modal"),
        "expected Key Help overlay to be opened by menu item 'help.keys'"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn check_for_new_mail_requests_a_sync_and_reports_the_outcome() {
    use normie_app::app::{MailCheck, MailCheckOutcome};
    use normie_sync::sync_engine::AccountSyncStatus;

    let mut tmp = seeded_app();
    let app = &mut tmp.app;
    let outcome = |app: &NormieApp| match &app.mail_check {
        MailCheck::Done { outcome, .. } => Some(*outcome),
        _ => None,
    };
    let cmd_shift_n = KeyEvent {
        key: Key::Command('n'),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };

    // Nothing is syncing (no accounts, or all need sign-in): say so rather than "Up to date".
    assert!(app.handle_key(&cmd_shift_n, None));
    assert_eq!(app.last_command.as_deref(), Some("mail.check"));
    assert_eq!(outcome(app), Some(MailCheckOutcome::NoAccounts));

    let requests = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&requests);
    app.sync_requester = Some(std::sync::Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        vec!["a".to_string(), "b".to_string()]
    }));

    // New mail on one account while the other fails still reports the mail.
    assert!(app.handle_key(&cmd_shift_n, None));
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    app.set_sync_status("a", AccountSyncStatus::Syncing);
    app.on_arrived_threads(&["a:1".to_string(), "a:2".to_string()]);
    app.set_sync_status("a", AccountSyncStatus::Idle);
    assert!(matches!(app.mail_check, MailCheck::Checking { .. }));
    app.set_sync_status("b", AccountSyncStatus::Error("timeout".to_string()));
    assert_eq!(outcome(app), Some(MailCheckOutcome::NewMail(2)));

    // The outcome clears itself once its display window passes.
    assert!(!app.advance_mail_check_at(normie_core::current_epoch_ms()));
    assert!(app.advance_mail_check_at(normie_core::current_epoch_ms() + 60_000));
    assert_eq!(app.mail_check, MailCheck::Idle);

    assert!(dispatch_command(app, "mail.check", None));
    app.set_sync_status("a", AccountSyncStatus::Idle);
    app.set_sync_status("b", AccountSyncStatus::Idle);
    assert_eq!(outcome(app), Some(MailCheckOutcome::UpToDate));

    assert!(dispatch_command(app, "mail.check", None));
    app.set_sync_status("a", AccountSyncStatus::Error("timeout".to_string()));
    app.set_sync_status("b", AccountSyncStatus::Idle);
    assert_eq!(outcome(app), Some(MailCheckOutcome::Failed));

    // An account that never reports back does not leave the badge checking forever.
    assert!(dispatch_command(app, "mail.check", None));
    assert!(app.advance_mail_check_at(normie_core::current_epoch_ms() + 60_000));
    assert_eq!(outcome(app), Some(MailCheckOutcome::Failed));
}

#[test]
fn every_registered_action_has_a_dispatch_handler() {
    // Dispatching each action for real would hit the updater and login item, so check the
    // dispatch table itself: an action listed in menus and the palette must not be a no-op.
    let source = include_str!("../src/commands.rs");
    let missing: Vec<&str> = normie_core::keymap::DEFAULT_ACTIONS
        .iter()
        .map(|a| a.id)
        .filter(|id| !source.contains(&format!("\"{id}\" =>")))
        .collect();
    assert!(missing.is_empty(), "actions with no handler: {missing:?}");
}

#[test]
fn vip_and_login_item_commands_change_state_and_say_so() {
    #[cfg(target_os = "macos")]
    use normie_app::shell::MemoryLoginItemBackend;
    #[cfg(target_os = "macos")]
    use rune::login_item::LoginItemStatus;

    let mut tmp = seeded_app();
    #[cfg(target_os = "macos")]
    let backend = std::sync::Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    #[cfg(target_os = "macos")]
    {
        tmp.app.login_item_backend = backend.clone();
        tmp.app.login_item_status = LoginItemStatus::Disabled;
    }
    let app = &mut tmp.app;
    let last_toast = |app: &NormieApp| app.toasts.last().map(|t| t.text.clone());

    let key = app.rows[app.selected].key.clone();
    let sender = app.rows[app.selected]
        .tags
        .sender
        .clone()
        .expect("seeded thread has a sender");
    let is_vip = |app: &NormieApp| {
        app.all_rows
            .iter()
            .find(|r| r.key == key)
            .is_some_and(|r| r.tags.vip)
    };
    // Start from a known state: the fake seed may already list this sender.
    app.store.set_vip(&sender, false).unwrap();
    app.refresh_inbox().unwrap();
    assert!(!is_vip(app));

    assert!(dispatch_command(app, "vip.add", None));
    assert!(is_vip(app));
    assert_eq!(last_toast(app), Some(format!("{sender} is a VIP")));

    assert!(dispatch_command(app, "vip.remove", None));
    assert!(!is_vip(app));
    assert_eq!(
        last_toast(app),
        Some(format!("{sender} is no longer a VIP"))
    );

    #[cfg(target_os = "macos")]
    {
        assert!(dispatch_command(app, "app.loginItem", None));
        assert_eq!(backend.current_status(), LoginItemStatus::Enabled);
        assert_eq!(last_toast(app).as_deref(), Some("Start at login is on"));

        assert!(dispatch_command(app, "app.loginItem", None));
        assert_eq!(backend.current_status(), LoginItemStatus::Disabled);
        assert_eq!(last_toast(app).as_deref(), Some("Start at login is off"));

        // macOS can accept the request but hold it for approval: that is not "on".
        backend.set_next_enable_result(Ok(LoginItemStatus::RequiresApproval));
        dispatch_command(app, "app.loginItem", None);
        assert!(
            last_toast(app).is_some_and(|t| t.contains("System Settings")),
            "expected the approval hint, got {:?}",
            last_toast(app)
        );
    }
}
