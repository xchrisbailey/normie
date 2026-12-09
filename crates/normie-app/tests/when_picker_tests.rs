use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-when-picker-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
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

fn send_key(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_cmd_shift(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn snooze_via_when_picker_unmounts_webview_moves_to_snoozed_split_and_unsnoozes() {
    let tmp = TempDir::new("snooze");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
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
    let initial_inbox = rt.state.rows.len();
    let target_key = rt.state.rows[1].key.clone();
    let target_thr = rt.state.rows[1].thread_key.clone();
    let target_acct = rt.state.rows[1].account_id.clone();

    // Move to second row and open Reader so we verify WKWebView unmounts behind WhenPicker.
    send_text(&mut rt, "j");
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.reader.is_some());
    assert_eq!(rt.native_views().len(), 1);

    // Press `h` to open Snooze WhenPicker -> modal overlay active, WKWebView unmounted.
    send_text(&mut rt, "h");
    assert!(rt.state.when_picker.open);
    assert!(rt.state.has_modal_overlay());
    assert!(rt.native_views().is_empty());
    assert!(rt.find("when-picker-modal").is_some());
    assert!(rt.find("when-picker-input").is_some());

    // Type "tomorrow 9" and press Enter -> snoozes thread, closes WhenPicker, advances Reader.
    for ch in "tomorrow 9".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    assert!(rt.find("when-picker-choice-0").is_some());
    send_key(&mut rt, Key::Enter);

    assert!(!rt.state.when_picker.open);
    assert_eq!(rt.state.rows.len(), initial_inbox - 1);
    assert!(store_check.next_snooze_wake_at().unwrap().is_some());

    // Close Reader and switch to Snoozed Split to inspect snoozed thread.
    send_key(&mut rt, Key::Escape);
    assert!(rt.state.reader.is_none());
    rt.state.open_split("snoozed", None);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), 1);
    assert_eq!(rt.state.rows[0].key, target_key);
    assert!(
        rt.find(&format!("snoozed-{target_acct}-{target_thr}"))
            .is_some()
    );

    // Press Shift-U to unsnooze -> returns to top of Inbox.
    send_shift_text(&mut rt, "U");
    assert!(rt.state.rows.is_empty());
    assert_eq!(store_check.next_snooze_wake_at().unwrap(), None);

    rt.state.open_split("inbox", None);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), initial_inbox);
    assert_eq!(rt.state.rows[0].key, target_key);
}

#[test]
fn composer_reminder_and_send_later_via_when_picker_persist_across_restart() {
    let tmp = TempDir::new("composer_when");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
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

    // Open Composer (`c`)
    send_text(&mut rt, "c");
    assert!(rt.state.composer.is_some());

    rt.try_click("composer-to").unwrap();
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "Scheduled & Reminded".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body").unwrap();
    for ch in "Let me know!".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    // Trigger Reminder picker via Cmd+Shift+H
    send_cmd_shift(&mut rt, Key::Text("h".to_string()));
    assert!(rt.state.when_picker.open);
    assert!(rt.find("when-picker-modal").is_some());

    for ch in "in 2 hours".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);

    assert!(!rt.state.when_picker.open);
    assert!(rt.state.composer.as_ref().unwrap().remind_at.is_some());
    assert!(rt.find("composer-reminder-line").is_some());

    // Trigger Send Later picker via Cmd+Shift+Enter
    send_cmd_shift(&mut rt, Key::Enter);
    assert!(rt.state.when_picker.open);
    for ch in "tomorrow 9am".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);

    assert!(!rt.state.when_picker.open);
    assert!(rt.state.composer.is_none());
    assert!(rt.find("outbox-toast").is_some());

    // Verify Outbox + Reminder persisted in SQLite across reopening Store
    drop(rt);
    drop(store_check);

    let reopened = Store::open(&db).unwrap();
    let outbox = reopened.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].message.subject, "Scheduled & Reminded");
    assert!(outbox[0].message.remind_at.is_some());
    assert!(outbox[0].send_at > outbox[0].created_at + 60_000);
    assert_eq!(reopened.list_reminders().unwrap().len(), 1);
}
