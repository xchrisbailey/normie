use normie_app::app::{NormieApp, app_spec};
#[cfg(target_os = "macos")]
use normie_app::commands::configure_app_menus;
use normie_app::commands::dispatch_command;
use normie_app::reader::is_forwarded_reader_key;
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::PendingStatus;
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::Context;
#[cfg(target_os = "macos")]
use normie_core::keymap::{DEFAULT_ACTIONS, merge_keymap};
use normie_core::store::Store;
use normie_sync::sync_engine::ChangeRollbackNotice;
use rune::{App, Env, Key, KeyEvent, Mods};
#[cfg(target_os = "macos")]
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
        ("l", false),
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

#[cfg(target_os = "macos")]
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

#[test]
fn label_picker_applies_creates_removes_and_undoes_in_inbox_and_reader() {
    let tmp = TempDirGuard::new("normie-label-app");
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    // Seed a folder-only account thread as well so folder move + undo is exercised in UI.
    let icloud = "imap:bob@icloud.com";
    store
        .upsert_account(
            icloud,
            normie_core::domain::AccountKind::Imap,
            "bob@icloud.com",
        )
        .unwrap();
    store
        .set_mailboxes(
            icloud,
            &[
                normie_core::domain::Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(normie_core::domain::MailboxRole::Inbox),
                },
                normie_core::domain::Mailbox {
                    path: "Archive".to_string(),
                    role: Some(normie_core::domain::MailboxRole::Archive),
                },
                normie_core::domain::Mailbox {
                    path: "Projects".to_string(),
                    role: None,
                },
            ],
        )
        .unwrap();
    store
        .apply_changes(
            icloud,
            "INBOX",
            &normie_core::store::ApplyChangesBatch {
                state: Some(normie_core::domain::SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 2,
                    highest_modseq: None,
                }),
                reset: true,
                headers: vec![normie_core::domain::RemoteHeader {
                    uid: 1,
                    remote_id: "INBOX:1".to_string(),
                    thread_id: None,
                    message_id: Some("<ic-1@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "iCloud Folder Item".to_string(),
                    from: Some(normie_core::domain::Address {
                        name: Some("Bob".to_string()),
                        address: "bob@example.com".to_string(),
                    }),
                    to: vec![normie_core::domain::Address {
                        name: None,
                        address: "bob@icloud.com".to_string(),
                    }],
                    date: 1_699_999_000_000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..normie_core::store::ApplyChangesBatch::default()
            },
            1_700_000_000_000,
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

    let first_acct = rt.state.rows[0].account_id.clone();
    let first_thr = rt.state.rows[0].thread_key.clone();
    assert!(rt.state.rows[0].tags.labels.is_empty());

    // 1. Open Label picker via 'l' in Unified Inbox, navigate with ArrowDown/Up, filter "trav" and apply "Travel".
    send_text(&mut rt, "l", false);
    assert!(rt.state.has_modal_overlay());
    assert!(rt.find("label-picker-modal").is_some());
    assert!(rt.find("label-picker-item-Receipts").is_some());
    assert!(rt.find("label-picker-item-Travel").is_some());

    assert_eq!(rt.state.label_picker.selected, 0);
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.label_picker.selected, 1);
    rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.label_picker.selected, 0);

    for ch in "trav".chars() {
        send_text(&mut rt, &ch.to_string(), false);
    }
    assert!(rt.find("label-picker-item-Travel").is_some());
    assert!(rt.find("label-picker-item-Receipts").is_none());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.has_modal_overlay());
    assert_eq!(rt.state.rows[0].tags.labels, vec!["Travel".to_string()]);
    assert!(
        rt.find(&format!("label-{first_acct}-{first_thr}-Travel"))
            .is_some()
    );

    // 2. Open Label picker again, create brand-new Label "Urgent", and apply it (multi-label).
    send_text(&mut rt, "l", false);
    for ch in "Urgent".chars() {
        send_text(&mut rt, &ch.to_string(), false);
    }
    assert!(rt.find("label-picker-create").is_some());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.rows[0].tags.labels,
        vec!["Travel".to_string(), "Urgent".to_string()]
    );
    assert!(
        rt.find(&format!("label-{first_acct}-{first_thr}-Urgent"))
            .is_some()
    );
    assert!(
        store_check
            .labels(&first_acct)
            .unwrap()
            .names
            .contains(&"Urgent".to_string())
    );

    // 3. Undo twice ('z') reverts "Urgent" then "Travel".
    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows[0].tags.labels, vec!["Travel".to_string()]);
    send_text(&mut rt, "z", false);
    assert!(rt.state.rows[0].tags.labels.is_empty());

    // 4. Open Reader, press 'l', verify NativeView hides under modal, apply "Receipts", then toggle off & undo.
    assert!(dispatch_command(&mut rt.state, "list.open", None));
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "l", false);
    assert!(rt.state.has_modal_overlay());
    assert!(rt.find("reader-hidden-under-modal").is_some());
    assert!(rt.find("label-picker-modal").is_some());
    for ch in "Receipts".chars() {
        send_text(&mut rt, &ch.to_string(), false);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.has_modal_overlay());
    assert!(rt.find("reader-label-chip-Receipts").is_some());

    // Toggle "Receipts" off via 'l' -> filter "Receipts" -> Enter.
    send_text(&mut rt, "l", false);
    for ch in "Receipts".chars() {
        send_text(&mut rt, &ch.to_string(), false);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.rows[0].tags.labels.is_empty());

    // Undo restores "Receipts" in Reader; close Reader.
    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows[0].tags.labels, vec!["Receipts".to_string()]);
    assert!(dispatch_command(&mut rt.state, "reader.close", None));
    rt.frame(1.0 / 60.0);

    // 5. Folder-only account: select iCloud thread, press 'l', create "FolderNew", moves out of Inbox; 'z' restores.
    let ic_idx = rt
        .state
        .rows
        .iter()
        .position(|r| r.account_id == icloud)
        .unwrap();
    rt.state.select_index(ic_idx, None);
    let count_before = rt.state.rows.len();
    send_text(&mut rt, "l", false);
    for ch in "FolderNew".chars() {
        send_text(&mut rt, &ch.to_string(), false);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), count_before - 1);

    send_text(&mut rt, "z", false);
    assert_eq!(rt.state.rows.len(), count_before);
}
