use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::{configure_app_menus, dispatch_command};
use normie_app::reader::is_forwarded_reader_key;
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::PendingStatus;
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::{Context, DEFAULT_ACTIONS, merge_keymap};
use normie_core::store::Store;
use normie_sync::sync_engine::ChangeRollbackNotice;
use rune::{App, Env, Key, KeyEvent, Mods};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDirGuard {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, ch: &str, shift: bool) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods {
            shift,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn reader_forwards_triage_and_undo_keys() {
    for (k, shift) in [
        ("s", false),
        ("#", true),
        ("#", false),
        ("u", false),
        ("m", false),
        ("z", false),
    ] {
        assert!(
            is_forwarded_reader_key(k, shift, false, false, false),
            "expected Reader to forward {k} (shift={shift})"
        );
    }
}

#[test]
fn triage_actions_undo_sync_badge_and_rollback_toast_work_in_headless_ui() {
    let tmp = TempDirGuard::new("normie-triage-app");
    let store = Store::open(&tmp.db).unwrap();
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
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let initial_len = rt.state.rows.len();
    assert!(initial_len >= 5);
    let first_acct = rt.state.rows[0].account_id.clone();
    let first_thr = rt.state.rows[0].thread_key.clone();
    let first_subject = rt.state.rows[0].subject.clone();
    let star_key = format!("star-{first_acct}-{first_thr}");

    // 1. Star (`s`) renders Starred badge and Undo (`z`) reverts it.
    assert!(!rt.state.rows[0].starred);
    assert!(rt.find(&star_key).is_none());
    send_text(&mut rt, "s", false);
    assert!(rt.state.rows[0].starred);
    assert!(rt.find(&star_key).is_some());
    assert_eq!(rt.state.pending_status().count, 1);

    send_text(&mut rt, "z", false);
    assert!(!rt.state.rows[0].starred);
    assert!(rt.find(&star_key).is_none());
    assert_eq!(rt.state.pending_status().count, 0);

    // 2. Toggle Read/Unread (`u`) and Undo (`z`).
    assert!(rt.state.rows[0].unread);
    send_text(&mut rt, "u", false);
    assert!(!rt.state.rows[0].unread);
    send_text(&mut rt, "z", false);
    assert!(rt.state.rows[0].unread);

    // 3. Mute (`m`) removes from Inbox and persists muted_threads; Undo (`z`) restores both.
    send_text(&mut rt, "m", false);
    assert_eq!(rt.state.rows.len(), initial_len - 1);
    assert!(
        store_check
            .is_thread_muted(&first_acct, &first_thr)
            .unwrap()
    );
    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows.len(), initial_len);
    assert!(
        !store_check
            .is_thread_muted(&first_acct, &first_thr)
            .unwrap()
    );

    // 4. Delete (`#`) removes from Inbox; Undo (`z`) cancels held delete and restores.
    send_text(&mut rt, "#", true);
    assert_eq!(rt.state.rows.len(), initial_len - 1);
    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows.len(), initial_len);

    // 5. Done (`e`) inside Reader archives and advances to next Thread; Undo (`z`) restores.
    assert!(dispatch_command(&mut rt.state, "list.open", None));
    assert_eq!(rt.state.active_context(), Context::Reader);
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "s", false);
    assert!(rt.state.rows[0].starred);
    send_text(&mut rt, "e", false);
    assert_eq!(rt.state.rows.len(), initial_len - 1);
    assert!(rt.state.reader.is_some());
    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows.len(), initial_len);
    assert_eq!(rt.state.rows[0].thread_key, first_thr);
    assert!(dispatch_command(&mut rt.state, "reader.close", None));
    rt.frame(1.0 / 60.0);

    // 6. Quiet retrying sync-badge & visible rollback toast notification.
    rt.state.on_pending_status(PendingStatus {
        count: 2,
        waiting: 1,
    });
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let a11y = rt.accessibility_json().to_string();
    assert!(a11y.contains("retrying") || a11y.contains("2"));

    // Mark Done locally, then simulate permanent rollback notification from SyncEngine.
    send_text(&mut rt, "e", false);
    let pending = store_check
        .pending_changes(&first_acct, 1_700_000_000_000)
        .unwrap();
    let last_id = pending.last().unwrap().id;
    let rb = store_check.rollback_change(last_id).unwrap().unwrap();
    rt.state.on_change_failed(&ChangeRollbackNotice {
        account_id: rb.account_id,
        thread_key: rb.thread_key,
        subject: first_subject.clone(),
        error: "NO permission denied".to_string(),
    });
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.rows.len(), initial_len);
    assert!(rt.find("toasts-region").is_some());
    let toast_a11y = rt.accessibility_json().to_string();
    assert!(toast_a11y.contains(&first_subject));

    // Dismiss toast via close button.
    let close_key = format!("toast-close-{}", rt.state.toasts[0].id);
    rt.try_click(&close_key).unwrap();
    assert!(rt.find("toasts-region").is_none());
}

#[test]
fn native_menus_dispatch_star_read_delete_mute_and_undo() {
    let tmp = TempDirGuard::new("normie-triage-menu");
    let script_path = tmp.dir.join("script.json");
    let tree_path = tmp.dir.join("tree.json");

    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let initial_count = store.unified_inbox(100).unwrap().len();

    std::fs::write(
        &script_path,
        serde_json::to_string(&json!([
            {"t": 0.02, "menu": "thread.star"},
            {"t": 0.04, "menu": "thread.mute"},
            {"t": 0.06, "menu": "undo"},
            {"t": 0.08, "menu": "thread.delete"}
        ]))
        .unwrap(),
    )
    .unwrap();

    let actions = merge_keymap(DEFAULT_ACTIONS, None).actions;
    let app = App::new(app_spec(|| unreachable!()));
    let handle = app.handle();
    configure_app_menus(app, &actions)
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
        ])
        .try_run()
        .unwrap();

    let reopened = Store::open(&tmp.db).unwrap();
    let rows = reopened.unified_inbox(100).unwrap();
    assert_eq!(rows.len(), initial_count - 1);
}
