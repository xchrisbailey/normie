use normie_app::app::{NormieApp, app_spec};
use normie_app::ui::search::ServerSearchState;
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{
    Account, AccountKind, AccountStatus, Address, Mailbox, MailboxRole, RemoteHeader,
};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::{ApplyChangesBatch, Store};
use normie_sync::provider::{FakeMailProvider, MailProvider};
use rune::{App, Env, Key, KeyEvent, Mods, TouchPhase};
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
            "normie-app-mobile-search-test-{}-{id}",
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

fn send_text(rt: &mut rune::Runtime<NormieApp>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
}

fn assert_44pt(rt: &rune::Runtime<NormieApp>, key: &str) -> [f32; 4] {
    let (rect, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("expected presented rect for {key}"));
    assert!(
        rect[2] >= 43.9 && rect[3] >= 43.9,
        "mobile target {key} must be >= 44x44 pt, got {}x{}",
        rect[2],
        rect[3]
    );
    rect
}

fn assert_within_vertical_bounds(rect: [f32; 4], top: f32, bottom: f32, label: &str) {
    assert!(
        rect[1] >= top - 0.5 && rect[1] + rect[3] <= bottom + 0.5,
        "{label} rect {rect:?} violates vertical bounds [{top}, {bottom}]"
    );
}

fn assert_no_overflow(rt: &rune::Runtime<NormieApp>, stage: &str) {
    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings at {stage}: {warnings:?}"
    );
}

fn mobile_runtime(
    providers: Vec<Box<dyn MailProvider>>,
) -> (TempDir, Store, rune::Runtime<NormieApp>) {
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

    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store_with_providers(
                store,
                providers,
                Appearance::default(),
                ColorMode::System,
            )
            .expect("init mobile NormieApp")
            .with_accounts(vec![Account {
                id: "fake:me@example.com".to_string(),
                kind: AccountKind::Fake,
                email: "me@example.com".to_string(),
                status: AccountStatus::Connected,
                identities: Vec::new(),
            }])
            .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    (tmp, store_check, rt)
}

#[test]
fn slice1_mobile_search_renders_safe_area_and_runs_local_fts5_offline() {
    let (_tmp, _store, mut rt) = mobile_runtime(vec![Box::new(
        FakeMailProvider::gmail("me@example.com").with_account_id("fake:me@example.com"),
    )]);

    rt.state.set_network_offline(true);
    rt.try_click("tool-search-btn").expect("tap search button");
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.search.open);
    assert!(rt.find("search-modal").is_some());
    let (modal_rect, _) = rt
        .presented("search-modal")
        .expect("search-modal presented");
    assert!(
        modal_rect[2] <= 393.0,
        "mobile search-modal width {} exceeds 393pt",
        modal_rect[2]
    );
    assert_within_vertical_bounds(modal_rect, 59.0, 852.0 - 310.0, "search-modal");

    let input_rect = assert_44pt(&rt, "search-input");
    let close_rect = assert_44pt(&rt, "search-close-btn");
    assert_within_vertical_bounds(input_rect, 59.0, 852.0 - 310.0, "search-input");
    assert_within_vertical_bounds(close_rect, 59.0, 852.0 - 310.0, "search-close-btn");
    assert_no_overflow(&rt, "mobile-search-empty");

    // Local SQLite FTS5 search returns cached results immediately while offline.
    send_text(&mut rt, "budget");
    assert!(
        !rt.state.search.results.is_empty(),
        "expected cached local FTS5 results for 'budget' offline"
    );
    let first_res = rt.state.search.results[0].clone();
    let first_key = format!(
        "search-result-{}-{}",
        first_res.account_id, first_res.thread_key
    );
    let res_rect = assert_44pt(&rt, &first_key);
    assert_within_vertical_bounds(res_rect, 59.0, 852.0 - 310.0, "search-result-0");
    assert_no_overflow(&rt, "mobile-search-results");

    // Close button dismisses Search.
    rt.try_click("search-close-btn")
        .expect("tap search-close-btn");
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.search.open);
    assert!(rt.find("search-modal").is_none());

    // Reopen, search again, tap result -> opens Thread in Reader.
    rt.try_click("tool-search-btn")
        .expect("reopen mobile search");
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "budget");
    rt.try_click(&first_key).expect("tap mobile search result");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.search.open);
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(first_res.key.as_str())
    );
}

#[test]
fn slice2_mobile_search_server_button_handles_offline_and_merges_server_results() {
    let older_raw = b"From: Katherine Johnson <katherine@example.com>\r\n\
Subject: Orbital Telemetry 2023\r\n\
Date: Sun, 01 Jan 2023 10:00:00 +0000\r\n\
Message-ID: <old-orbit@normie.test>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
Archived orbital trajectory telemetry calculations.\r\n"
        .to_vec();

    let fake_provider = FakeMailProvider::gmail("me@example.com")
        .with_account_id("fake:me@example.com")
        .with_raw_message("[Gmail]/All Mail", 999, older_raw);

    let (_tmp, store, mut rt) = mobile_runtime(vec![Box::new(fake_provider)]);

    // Seed one newer local cached Thread also matching "telemetry".
    store
        .apply_changes(
            "fake:me@example.com",
            "INBOX",
            &ApplyChangesBatch {
                headers: vec![RemoteHeader {
                    uid: 500,
                    remote_id: "500".to_string(),
                    thread_id: Some("thr-local-telemetry".to_string()),
                    message_id: Some("<local-tel@normie.test>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Local Telemetry Note".to_string(),
                    from: Some(Address {
                        name: Some("Grace Hopper".to_string()),
                        address: "grace@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: 1_699_999_900_000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            1_700_000_000_000,
        )
        .unwrap();
    rt.state.refresh_inbox().unwrap();

    rt.try_click("tool-search-btn").expect("tap search button");
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    send_text(&mut rt, "telemetry");
    assert_eq!(rt.state.search.results.len(), 1);
    assert_eq!(rt.state.search.results[0].subject, "Local Telemetry Note");

    let btn_rect = assert_44pt(&rt, "search-server-btn");
    assert_within_vertical_bounds(btn_rect, 59.0, 852.0 - 310.0, "search-server-btn");
    assert_no_overflow(&rt, "mobile-search-before-server");

    // 1. Tapping Search server while offline surfaces an offline error, keeps local results, and allows retry.
    rt.state.set_network_offline(true);
    rt.try_click("search-server-btn")
        .expect("tap search-server-btn while offline");
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.search.server,
        ServerSearchState::Error(_)
    ));
    assert_eq!(rt.state.search.results.len(), 1);
    assert!(rt.find("search-server-status").is_some());
    assert!(
        rt.find("search-server-btn").is_some(),
        "search-server-btn should remain available to retry after error"
    );
    assert_no_overflow(&rt, "mobile-search-offline-error");

    // 2. Back online: tap Search server -> merges server result alongside local result.
    rt.state.set_network_offline(false);
    rt.try_click("search-server-btn")
        .expect("tap search-server-btn online");
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.search.server,
        ServerSearchState::Done { fetched: 1 }
    );
    assert_eq!(rt.state.search.results.len(), 2);
    assert_eq!(rt.state.search.results[0].subject, "Local Telemetry Note");
    assert_eq!(rt.state.search.results[1].subject, "Orbital Telemetry 2023");
    assert!(rt.find("search-server-status").is_some());
    assert_no_overflow(&rt, "mobile-search-merged-results");

    // Tapping the older server-fetched result opens it in Reader.
    let server_row = rt.state.search.results[1].clone();
    let server_key = format!(
        "search-result-{}-{}",
        server_row.account_id, server_row.thread_key
    );
    assert_44pt(&rt, &server_key);
    rt.try_click(&server_key)
        .expect("open server-fetched result");
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.search.open);
    let reader = rt.state.reader.as_ref().expect("Reader open");
    assert_eq!(reader.key, server_row.key);
    assert_eq!(reader.subject, "Orbital Telemetry 2023");
}

fn swipe_touch(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    for step in 1..=4 {
        let frac = step as f32 / 4.0;
        let x = start.0 + (end.0 - start.0) * frac;
        let y = start.1 + (end.1 - start.1) * frac;
        rt.touch(id, TouchPhase::Moved, x, y, t0 + 0.02 * f64::from(step));
        rt.frame(1.0 / 60.0);
    }
    rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.12);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn slice3_mobile_labels_bottom_sheet_supports_gmail_multiselect_folder_move_and_reader() {
    let older_raw = b"From: Katherine Johnson <katherine@example.com>\r\n\
Subject: Archived Mission Brief\r\n\
Date: Sun, 01 Jan 2023 10:00:00 +0000\r\n\
Message-ID: <old-mission@normie.test>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
Archived mission details.\r\n"
        .to_vec();

    let fake_provider = FakeMailProvider::gmail("me@example.com")
        .with_account_id("fake:me@example.com")
        .with_raw_message("[Gmail]/All Mail", 998, older_raw);

    let (_tmp, store, mut rt) = mobile_runtime(vec![Box::new(fake_provider)]);

    // Seed a folder-only IMAP account Thread in INBOX as well.
    let icloud = "imap:bob@icloud.com";
    store
        .upsert_account(icloud, AccountKind::Imap, "bob@icloud.com")
        .unwrap();
    store
        .set_mailboxes(
            icloud,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
                Mailbox {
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
            &ApplyChangesBatch {
                headers: vec![RemoteHeader {
                    uid: 1,
                    remote_id: "INBOX:1".to_string(),
                    thread_id: None,
                    message_id: Some("<ic-mob-1@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "iCloud Folder Move Item".to_string(),
                    from: Some(Address {
                        name: Some("Bob".to_string()),
                        address: "bob@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "bob@icloud.com".to_string(),
                    }],
                    date: 1_800_000_000_000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            1_800_000_000_000,
        )
        .unwrap();
    rt.state.refresh_inbox().unwrap();
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    // 1. Open Labels bottom sheet for a Gmail Thread via swipe More -> Label.
    let gmail_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.account_id == "fake:me@example.com" && r.tags.labels.is_empty())
        .expect("unlabeled Gmail row")
        .clone();
    let gmail_inner = format!("inner-{}-{}", gmail_row.account_id, gmail_row.thread_key);
    let gmail_more = format!("row-more-{}-{}", gmail_row.account_id, gmail_row.thread_key);
    let (g_rect, _) = rt.presented(&gmail_inner).expect("gmail row presented");
    let g_y = g_rect[1] + g_rect[3] * 0.5;
    swipe_touch(&mut rt, 1, (320.0, g_y), (210.0, g_y), 0.1);
    rt.try_click(&gmail_more).expect("tap swipe More");
    rt.frame(1.0 / 60.0);
    rt.try_click("swipe-more-label")
        .expect("tap swipe More -> Label");
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.label_picker.open);
    assert!(!rt.state.label_picker.moves);

    // Verify bottom-sheet anchoring (anchored near bottom above keyboard, NOT vertically centered).
    let (modal_rect, _) = rt
        .presented("label-picker-modal")
        .expect("label-picker-modal presented");
    let max_bottom = 852.0 - 310.0;
    assert_within_vertical_bounds(modal_rect, 59.0, max_bottom, "label-picker-modal");
    assert!(
        modal_rect[1] + modal_rect[3] >= max_bottom - 16.0,
        "Labels modal should anchor at bottom above keyboard ({max_bottom}), got rect {modal_rect:?}"
    );
    assert_44pt(&rt, "label-picker-close-btn");
    assert_44pt(&rt, "label-picker-input");
    assert_44pt(&rt, "label-picker-item-Travel");
    assert_no_overflow(&rt, "labels-bottom-sheet-gmail");

    // Filter and apply first label "Travel".
    rt.try_click("label-picker-input").unwrap();
    send_text(&mut rt, "Trav");
    rt.try_click("label-picker-item-Travel")
        .expect("apply Travel");
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.label_picker.open);

    // 2. Open that Gmail Thread in Reader and invoke open_label_picker (Reader More -> Label hook).
    let gmail_idx = rt
        .state
        .rows
        .iter()
        .position(|r| r.key == gmail_row.key)
        .unwrap();
    assert!(rt.state.open_thread_at(gmail_idx, None));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open_label_picker(None));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.label_picker.open);
    assert_eq!(rt.state.label_picker.thread_key, gmail_row.key);
    assert!(rt.state.label_picker.applied.iter().any(|l| l == "Travel"));

    // Multi-select second label "Receipts" -> both Travel and Receipts are applied.
    rt.try_click("label-picker-item-Receipts")
        .expect("apply Receipts");
    rt.frame(1.0 / 60.0);
    let updated_gmail = rt
        .state
        .rows
        .iter()
        .find(|r| r.key == gmail_row.key)
        .unwrap()
        .clone();
    assert_eq!(
        updated_gmail.tags.labels,
        vec!["Travel".to_string(), "Receipts".to_string()]
    );

    // Toggle "Travel" off while keeping "Receipts".
    assert!(rt.state.open_label_picker(None));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.try_click("label-picker-item-Travel")
        .expect("toggle Travel off");
    rt.frame(1.0 / 60.0);
    let toggled_gmail = rt
        .state
        .rows
        .iter()
        .find(|r| r.key == gmail_row.key)
        .unwrap()
        .clone();
    assert_eq!(toggled_gmail.tags.labels, vec!["Receipts".to_string()]);
    rt.state.close_reader(None);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // 3. Folder-only IMAP single-move via swipe More -> Label.
    let icloud_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.account_id == icloud)
        .expect("iCloud row in Inbox")
        .clone();
    let ic_inner = format!("inner-{}-{}", icloud_row.account_id, icloud_row.thread_key);
    let ic_more = format!(
        "row-more-{}-{}",
        icloud_row.account_id, icloud_row.thread_key
    );
    let (ic_rect, _) = rt.presented(&ic_inner).expect("iCloud row presented");
    let ic_y = ic_rect[1] + ic_rect[3] * 0.5;
    swipe_touch(&mut rt, 2, (320.0, ic_y), (210.0, ic_y), 1.0);
    rt.try_click(&ic_more).expect("tap iCloud More");
    rt.frame(1.0 / 60.0);
    rt.try_click("swipe-more-label")
        .expect("tap iCloud More -> Label");
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.label_picker.open);
    assert!(rt.state.label_picker.moves);
    assert_44pt(&rt, "label-picker-item-Projects");
    assert_no_overflow(&rt, "labels-bottom-sheet-folder-move");

    rt.try_click("label-picker-input").unwrap();
    send_text(&mut rt, "Proj");
    assert!(rt.find("label-picker-item-Archive").is_none());
    let rows_before_move = rt.state.rows.len();
    rt.try_click("label-picker-item-Projects")
        .expect("move to Projects");
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.label_picker.open);
    assert_eq!(rt.state.rows.len(), rows_before_move - 1);
    assert!(!rt.state.rows.iter().any(|r| r.key == icloud_row.key));
    assert!(rt.state.undo_last(None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rows.len(), rows_before_move);
    assert!(rt.state.rows.iter().any(|r| r.key == icloud_row.key));

    // 4. Reader opened on an archived/server-searched Thread (NOT in self.rows):
    //    open_label_picker must target the Reader Thread rather than rows[selected].
    rt.try_click("tool-search-btn").unwrap();
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "mission");
    rt.try_click("search-server-btn").unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.search.results.len(), 1);
    let archived = rt.state.search.results[0].clone();
    assert!(!rt.state.rows.iter().any(|r| r.key == archived.key));
    let archived_res_key = format!(
        "search-result-{}-{}",
        archived.account_id, archived.thread_key
    );
    rt.try_click(&archived_res_key).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(archived.key.as_str())
    );

    assert!(rt.state.open_label_picker(None));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.label_picker.thread_key, archived.key,
        "Reader open_label_picker must target active Reader Thread even when outside Inbox rows"
    );
    rt.try_click("label-picker-item-Travel")
        .expect("apply Travel to archived Reader Thread");
    rt.frame(1.0 / 60.0);
    let reloaded = store
        .thread_row(&archived.account_id, &archived.thread_key)
        .unwrap()
        .unwrap();
    assert!(reloaded.tags.labels.iter().any(|l| l == "Travel"));
    assert!(rt.state.undo_last(None));
    let reverted = store
        .thread_row(&archived.account_id, &archived.thread_key)
        .unwrap()
        .unwrap();
    assert!(!reverted.tags.labels.iter().any(|l| l == "Travel"));
}
