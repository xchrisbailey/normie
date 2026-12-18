use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, TouchPhase};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-mobile-reader-test-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn mobile_runtime() -> (TempDir, rune::Runtime<NormieApp>) {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    (tmp, rt)
}

fn touch_swipe(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    let mid_x = start.0 + (end.0 - start.0) * 0.5;
    let mid_y = start.1 + (end.1 - start.1) * 0.5;
    rt.touch(id, TouchPhase::Moved, mid_x, mid_y, t0 + 0.02);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Moved, end.0, end.1, t0 + 0.04);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.06);
    rt.frame(1.0 / 60.0);
}

#[test]
fn mobile_tap_thread_pushes_full_screen_reader_with_safe_areas_and_44pt_targets() {
    let (_tmp, mut rt) = mobile_runtime();

    let first = rt.state.rows[0].clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("tap first thread row");
    rt.frame(1.0 / 60.0);

    assert!(
        rt.state.reader.is_some(),
        "tapping Thread row must push Reader"
    );
    assert_eq!(rt.native_views().len(), 1, "Reader must mount NativeView");

    for key in [
        "reader-bar",
        "reader-back",
        "reader-subject",
        "images-bar",
        "load-images-btn",
        "always-images-btn",
        "reader-webview",
        "reader-bottom-bar",
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        assert!(
            rt.find(key).is_some(),
            "missing mobile Reader element {key}"
        );
    }

    for key in [
        "reader-back",
        "load-images-btn",
        "always-images-btn",
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing presented rect for {key}"));
        assert!(
            rect[2] >= 43.9 && rect[3] >= 43.9,
            "mobile Reader target {key} must be >= 44x44 pt, got {}x{}",
            rect[2],
            rect[3]
        );
    }

    let (back_rect, _) = rt.presented("reader-back").expect("reader-back rect");
    assert!(
        back_rect[1] >= 59.0,
        "reader-back y={} must clear top safe area 59",
        back_rect[1]
    );

    let (done_rect, _) = rt.presented("reader-done").expect("reader-done rect");
    assert!(
        done_rect[1] + done_rect[3] <= 852.0 - 34.0,
        "reader-done bottom={} must clear bottom safe area 34",
        done_rect[1] + done_rect[3]
    );

    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected mobile Reader overflow warnings: {warnings:?}"
    );
}

#[test]
fn mobile_reader_edge_swipe_back_and_triage_bar_actions_work() {
    let (_tmp, mut rt) = mobile_runtime();

    let first = rt.state.rows[0].clone();
    let first_key = first.key.clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("tap first thread row");
    rt.frame(1.0 / 60.0);

    // 1. Tap-to-load remote images
    assert!(
        rt.state
            .reader
            .as_ref()
            .unwrap()
            .has_blocked_remote_images(),
        "seeded newsletter should start with blocked remote images"
    );
    rt.try_click("load-images-btn")
        .expect("tap load-images-btn");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .reader
            .as_ref()
            .unwrap()
            .has_blocked_remote_images(),
        "tapping load-images-btn must unlock remote images"
    );

    // 2. Left-edge swipe back closes Reader
    touch_swipe(&mut rt, 1, (8.0, 320.0), (140.0, 322.0), 0.1);
    assert!(
        rt.state.reader.is_none(),
        "left-edge swipe right must close Reader back to Inbox"
    );
    assert!(rt.find("inbox-scroll").is_some());

    // 3. Re-open Thread and test bottom triage bar: More -> Star, Snooze, Reply, Done
    rt.try_click(&row_key).expect("re-open first thread row");
    rt.frame(1.0 / 60.0);

    rt.try_click("reader-more").expect("tap More");
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("reader-more-sheet").is_some(),
        "More sheet must open"
    );
    assert!(
        rt.native_views().is_empty(),
        "More sheet must unmount NativeView on iOS"
    );
    for btn in [
        "reader-more-reply-all",
        "reader-more-forward",
        "reader-more-star",
        "reader-more-read",
        "reader-more-label",
        "reader-more-mute",
        "reader-more-delete",
        "reader-more-cancel",
    ] {
        let (rect, _) = rt
            .presented(btn)
            .unwrap_or_else(|| panic!("missing More sheet button {btn}"));
        assert!(rect[3] >= 43.9, "{btn} height {} < 44", rect[3]);
    }
    rt.try_click("reader-more-star").expect("tap Star in More");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("reader-more-sheet").is_none());
    assert!(rt.state.rows[0].starred);
    assert_eq!(rt.native_views().len(), 1);

    // Snooze picker from bottom bar
    rt.try_click("reader-snooze").expect("tap Snooze");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.when_picker.open);
    assert!(rt.native_views().is_empty());
    let (wp_rect, _) = rt
        .presented("when-picker-modal")
        .expect("when-picker-modal");
    assert!(
        wp_rect[2] <= 393.0,
        "when-picker-modal width {} exceeds 393pt viewport",
        wp_rect[2]
    );
    rt.try_click("when-picker-close-btn")
        .expect("close when picker");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.when_picker.open);
    assert_eq!(rt.native_views().len(), 1);

    // Reply from bottom bar
    rt.try_click("reader-reply").expect("tap Reply");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composer.is_some());
    assert!(rt.native_views().is_empty());
    rt.try_click("composer-close-btn").expect("close composer");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composer.is_none());
    assert_eq!(rt.native_views().len(), 1);

    // Done from bottom bar
    rt.try_click("reader-done").expect("tap Done");
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state.rows.iter().any(|r| r.key == first_key),
        "Done in Reader must mark the active Thread Done"
    );
}

#[test]
fn mobile_reader_triage_and_more_sheet_act_on_archived_reader_thread_not_selected_row() {
    use normie_core::domain::{
        Address, Mailbox, MailboxRole, RemoteHeader, SyncState, ThreadAction, thread_row_key,
    };
    use normie_core::store::ApplyChangesBatch;

    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let now_ms = 1_700_000_000_000_i64;
    let acct = "gmail:me@example.com";
    store
        .upsert_account(
            acct,
            normie_core::domain::AccountKind::Gmail,
            "me@example.com",
        )
        .unwrap();
    store
        .set_mailboxes(
            acct,
            &[Mailbox {
                path: "[Gmail]/All Mail".to_string(),
                role: Some(MailboxRole::All),
            }],
        )
        .unwrap();

    let header = |uid: u32, tid: &str, subj: &str, labels: Vec<&str>| RemoteHeader {
        uid,
        remote_id: format!("r-{uid}"),
        thread_id: Some(tid.to_string()),
        message_id: Some(format!("<{tid}@example.com>")),
        in_reply_to: None,
        references: None,
        subject: subj.to_string(),
        from: Some(Address {
            name: Some("Sender".to_string()),
            address: "sender@example.com".to_string(),
        }),
        to: vec![Address {
            name: None,
            address: "me@example.com".to_string(),
        }],
        date: now_ms - (uid as i64) * 1_000,
        flags: Vec::new(),
        labels: labels.into_iter().map(str::to_string).collect(),
        is_list: Some(false),
    };

    store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 10,
                    highest_modseq: Some("1".to_string()),
                }),
                reset: false,
                headers: vec![
                    header(1, "th-inbox", "Inbox First Thread", vec!["\\Inbox"]),
                    header(2, "th-arch-1", "Archived One", vec![]),
                    header(3, "th-arch-2", "Archived Two", vec![]),
                    header(4, "th-arch-3", "Archived Three", vec![]),
                ],
                ..ApplyChangesBatch::default()
            },
            now_ms,
        )
        .unwrap();
    // Seed an available label "Travel" via a temporary label action on th-arch-2, then remove it.
    let arch2_key = thread_row_key(acct, "th-arch-2");
    store
        .record_action(
            &arch2_key,
            &ThreadAction::Label {
                label: "Travel".to_string(),
                on: true,
            },
            now_ms,
            0,
        )
        .unwrap();
    store
        .record_action(
            &arch2_key,
            &ThreadAction::Label {
                label: "Travel".to_string(),
                on: false,
            },
            now_ms,
            0,
        )
        .unwrap();

    let store_check = store.clone();
    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let inbox_key = thread_row_key(acct, "th-inbox");
    assert_eq!(rt.state.rows.len(), 1);
    assert_eq!(rt.state.rows[0].key, inbox_key);

    // Open archived thread th-arch-1 in Reader while Inbox row[0] remains selected_row().
    // Opening an unread Thread marks th-arch-1 read without modifying th-inbox.
    let arch1_row = store_check
        .thread_row(acct, "th-arch-1")
        .unwrap()
        .expect("th-arch-1");
    assert!(rt.state.open_thread_row(arch1_row, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_row().unwrap().key, inbox_key);
    assert!(
        !store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .unread,
        "opening unread archived Thread must mark th-arch-1 read"
    );
    assert!(
        rt.state.rows[0].unread,
        "opening th-arch-1 must not mark selected inbox row read"
    );

    // 1. Star in More sheet stars th-arch-1 (NOT th-inbox) and updates More sheet label to Unstar.
    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more-star").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .starred
    );
    assert!(
        !rt.state.rows[0].starred,
        "selected inbox row must not be starred"
    );

    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.accessibility_json().to_string().contains("Unstar"),
        "More sheet must show Unstar for starred archived Reader thread"
    );

    // 2. Toggle Read in More sheet marks th-arch-1 unread (NOT th-inbox), then back to read.
    rt.try_click("reader-more-read").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .unread
    );
    assert!(
        rt.state.rows[0].unread,
        "selected inbox row must stay unread"
    );

    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.accessibility_json().to_string().contains("Mark Read"),
        "More sheet must show Mark Read for unread archived Reader thread"
    );
    rt.try_click("reader-more-read").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        !store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .unread
    );
    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.accessibility_json().to_string().contains("Mark Unread"),
        "More sheet must show Mark Unread for read archived Reader thread"
    );

    // 3. Apply Label in More sheet labels th-arch-1 (NOT th-inbox) and renders chip in Reader.
    rt.try_click("reader-more-label").unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("label-picker-item-Travel").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .tags
            .labels
            .iter()
            .any(|l| l == "Travel")
    );
    assert!(rt.find("reader-label-chip-Travel").is_some());
    assert!(rt.state.rows[0].tags.labels.is_empty());

    // 4. Mute in More sheet mutes th-arch-1 (NOT th-inbox) and closes Reader cleanly.
    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more-mute").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        store_check
            .thread_row(acct, "th-arch-1")
            .unwrap()
            .unwrap()
            .tags
            .muted
    );
    assert!(rt.state.reader.is_none());
    assert_eq!(rt.state.rows.len(), 1);
    assert!(!rt.state.rows[0].tags.muted);

    // 5. Done in Reader bottom bar acts on th-arch-2 (NOT th-inbox) and leaves th-inbox in Inbox.
    let arch2_row = store_check.thread_row(acct, "th-arch-2").unwrap().unwrap();
    assert!(rt.state.open_thread_row(arch2_row, None));
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-done").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.reader.is_none());
    assert_eq!(rt.state.undo_stack.last().unwrap().key, arch2_key);
    assert_eq!(rt.state.rows.len(), 1);
    assert_eq!(rt.state.rows[0].key, inbox_key);

    // 6. Delete in Reader More sheet deletes th-arch-3 (NOT th-inbox).
    let arch3_key = thread_row_key(acct, "th-arch-3");
    let arch3_row = store_check.thread_row(acct, "th-arch-3").unwrap().unwrap();
    assert!(rt.state.open_thread_row(arch3_row, None));
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more-delete").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.reader.is_none());
    assert_eq!(rt.state.undo_stack.last().unwrap().key, arch3_key);
    let pending = store_check.pending_changes(acct, i64::MAX).unwrap();
    assert!(
        pending.iter().any(|c| {
            c.thread_key == "th-arch-3"
                && c.edit
                    .add_labels
                    .as_ref()
                    .is_some_and(|ls| ls.iter().any(|l| l == "\\Trash"))
        }),
        "Delete in More sheet must queue Trash edit for th-arch-3: {pending:?}"
    );
    assert!(!pending.iter().any(|c| c.thread_key == "th-inbox"));
    assert_eq!(rt.state.rows.len(), 1);
    assert_eq!(rt.state.rows[0].key, inbox_key);
}

#[test]
fn mobile_tap_unread_thread_marks_read_updates_badge_and_queues_replay() {
    use std::sync::{Arc, Mutex};

    let tmp = TempDir::new();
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
    let replays: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let replays_cb = Arc::clone(&replays);

    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile NormieApp")
                .with_app_handle(handle)
                .with_replay_requester(Arc::new(move |acct_id| {
                    replays_cb.lock().unwrap().push(acct_id.to_string());
                }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let unread_idx = rt
        .state
        .rows
        .iter()
        .position(|r| r.unread)
        .expect("seeded mobile inbox must contain at least one unread thread");
    let target = rt.state.rows[unread_idx].clone();
    let badge_before = rt.state.unread_badge_count();
    let row_key = format!("row-{}-{}", target.account_id, target.thread_key);

    rt.try_click(&row_key).expect("tap unread thread row");
    rt.frame(1.0 / 60.0);

    assert!(rt.state.reader.is_some());
    assert!(
        !rt.state.rows[unread_idx].unread,
        "tapping unread Thread on mobile must clear rows[idx].unread"
    );
    assert!(
        !rt.state
            .all_rows
            .iter()
            .find(|r| r.key == target.key)
            .unwrap()
            .unread,
        "tapping unread Thread on mobile must clear all_rows unread"
    );
    assert!(
        !store_check
            .thread_row(&target.account_id, &target.thread_key)
            .unwrap()
            .unwrap()
            .unread,
        "tapping unread Thread on mobile must mark it read in SQLite"
    );
    assert_eq!(rt.state.unread_badge_count(), badge_before - 1);
    assert_eq!(
        replays.lock().unwrap().as_slice(),
        &[target.account_id.as_str()]
    );
    let pending = store_check
        .pending_changes(&target.account_id, i64::MAX)
        .unwrap();
    assert!(
        pending.iter().any(|c| {
            c.thread_key == target.thread_key
                && c.edit
                    .add_flags
                    .as_ref()
                    .is_some_and(|fs| fs.iter().any(|f| f == "\\Seen"))
        }),
        "tapping unread Thread on mobile must queue \\Seen pending change: {pending:?}"
    );

    // More sheet should now offer "Mark Unread", and tapping it marks the Thread unread again.
    rt.try_click("reader-more").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(
        rt.accessibility_json().to_string().contains("Mark Unread"),
        "More sheet must show Mark Unread after opening unread Thread"
    );
    rt.try_click("reader-more-read").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.rows[unread_idx].unread);
    assert_eq!(rt.state.unread_badge_count(), badge_before);
}
