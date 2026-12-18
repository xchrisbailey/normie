#[cfg(not(target_os = "macos"))]
use normie_app::app::NormieApp;
#[cfg(target_os = "macos")]
use normie_app::app::{NormieApp, app_spec};
use normie_app::shell::{
    MAX_IOS_SCHEDULED_NOTIFICATIONS, NOTIFY_QUIET_MS, RecordingBadgeSink,
    RecordingNotificationSink, RecordingScheduledNotificationSink, ScheduledNotificationKind,
    unread_badge_count,
};
#[cfg(target_os = "macos")]
use normie_app::shell::{
    MemoryLoginItemBackend, RecordingTraySink, build_tray_icon, format_tray_title,
};
#[cfg(target_os = "macos")]
use normie_app::ui::settings::SettingsTab;
#[cfg(target_os = "macos")]
use normie_app::updater::UpdateState;
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{AccountKind, Address, Mailbox, MailboxRole, RemoteHeader, SyncState};
use normie_core::splits::SplitEntry;
use normie_core::store::{ApplyChangesBatch, Store};
#[cfg(target_os = "macos")]
use rune::login_item::{LoginItemError, LoginItemStatus};
#[cfg(target_os = "macos")]
use rune::{App, Env, TrayEvent, TrayItem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-shell-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn seed_inbox_thread(
    store: &Store,
    acct_id: &str,
    uid: u32,
    thread_id: &str,
    from_addr: &str,
    subject: &str,
    unread: bool,
) -> String {
    let flags = if unread {
        vec![]
    } else {
        vec!["\\Seen".to_string()]
    };
    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "1".to_string(),
            uid_next: uid + 1,
            highest_modseq: Some(uid.to_string()),
        }),
        reset: false,
        headers: vec![RemoteHeader {
            uid,
            remote_id: format!("gm-{uid}"),
            thread_id: Some(thread_id.to_string()),
            message_id: Some(format!("<m-{uid}@example.com>")),
            in_reply_to: None,
            references: None,
            subject: subject.to_string(),
            from: Some(Address {
                name: Some("Sender".to_string()),
                address: from_addr.to_string(),
            }),
            to: vec![Address {
                name: None,
                address: "me@example.com".to_string(),
            }],
            date: 1_700_000_000_000 + i64::from(uid) * 1000,
            flags,
            labels: vec!["\\Inbox".to_string()],
            is_list: Some(false),
        }],
        flag_changes: vec![],
        vanished: vec![],
    };
    store
        .apply_changes(acct_id, "[Gmail]/All Mail", &batch, 1_700_000_100_000)
        .unwrap();
    normie_core::domain::thread_row_key(acct_id, thread_id)
}

#[cfg(target_os = "macos")]
#[test]
fn tray_badge_counts_unread_threads_and_updates_menu_on_triage_and_window_lifecycle() {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:me@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(acct, &["me@example.com".to_string()])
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

    seed_inbox_thread(&store, acct, 1, "t1", "a@example.com", "One", false);
    seed_inbox_thread(&store, acct, 2, "t2", "b@example.com", "Two", true);
    seed_inbox_thread(&store, acct, 3, "t3", "c@example.com", "Three", true);

    // Bundled template icon decodes cleanly at both 1x and 2x scales.
    build_tray_icon().expect("bundled trayTemplate PNGs should decode cleanly");
    assert_eq!(format_tray_title(0), "");
    assert_eq!(format_tray_title(2), "2");

    let tray_sink = Arc::new(RecordingTraySink::default());
    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::System)
        .unwrap()
        .with_tray_sink(tray_sink.clone());

    assert_eq!(app.tray_unread_count(), 2);
    assert_eq!(tray_sink.latest_title(), "2");
    let menu = tray_sink.latest_menu();
    assert!(menu.iter().any(|i| matches!(i, TrayItem::Action { id, label, .. } if id == "tray.show" && label == "Show Normie")));
    assert!(menu.iter().any(|i| matches!(i, TrayItem::Action { id, label, .. } if id == "tray.update.check" && label == "Check for Updates")));
    assert!(menu.iter().any(|i| matches!(i, TrayItem::KeyEquivalent { item, .. } if matches!(&**item, TrayItem::Action { id, .. } if id == "tray.quit"))));

    // Closing the main window marks it hidden without clearing state, and reopen restores it.
    app.on_window_closed();
    assert!(app.window_hidden);
    app.reopen_main_window(None);
    assert!(!app.window_hidden);

    // Marking one unread thread Done drops unread count to 1 and updates the tray title.
    assert!(app.mark_selected_done(None));
    assert_eq!(app.tray_unread_count(), 1);
    assert_eq!(tray_sink.latest_title(), "1");

    // Marking the remaining unread thread Done drops unread count to 0 -> empty tray title.
    assert!(app.mark_selected_done(None));
    assert_eq!(app.tray_unread_count(), 0);
    assert_eq!(tray_sink.latest_title(), "");

    // Applying a ReadyToRestart update switches tray menu item to Restart to Update.
    app.apply_update_state(
        UpdateState::ReadyToRestart {
            version: "0.3.0".to_string(),
            notes: "New release".to_string(),
            target_app: PathBuf::from("/Applications/Normie.app"),
        },
        false,
    );
    let updated_menu = tray_sink.latest_menu();
    assert!(updated_menu.iter().any(|i| matches!(i, TrayItem::Action { id, label, .. } if id == "tray.update.install" && label == "Restart to Update")));
}

#[test]
fn notifications_filter_by_notifying_split_dedup_and_click_opens_thread() {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:me@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(acct, &["me@example.com".to_string()])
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

    let key_alert = seed_inbox_thread(
        &store,
        acct,
        10,
        "t-alert",
        "alerts@example.com",
        "Server Alert",
        true,
    );
    let key_other = seed_inbox_thread(
        &store,
        acct,
        11,
        "t-other",
        "stranger@example.com",
        "Cold Outreach",
        true,
    );

    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let mut app = NormieApp::from_store(store, Appearance::default(), ColorMode::System)
        .unwrap()
        .with_splits_path(tmp.dir.join("splits.json"))
        .with_notification_sink(notify_sink.clone());

    app.create_split(SplitEntry {
        id: "alerts".to_string(),
        name: Some("Alerts".to_string()),
        notify: Some(true),
        from: Some(normie_core::splits::StringOrList::One(
            "alerts@example.com".to_string(),
        )),
        account: None,
        label: None,
        newsletter: None,
        vip: None,
    })
    .unwrap();

    let t0 = 1_700_000_000_000i64;
    let emitted = app.on_arrived_threads_at(&[key_alert.clone(), key_other], t0);
    assert_eq!(emitted, 1);
    let posted = notify_sink.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].thread_key, key_alert);
    assert_eq!(posted[0].body, "Server Alert");

    // Duplicate arrival inside NOTIFY_QUIET_MS is suppressed.
    assert_eq!(
        app.on_arrived_threads_at(std::slice::from_ref(&key_alert), t0 + 60_000),
        0
    );
    assert_eq!(notify_sink.posted().len(), 1);

    // Arrival after NOTIFY_QUIET_MS emits again.
    assert_eq!(
        app.on_arrived_threads_at(std::slice::from_ref(&key_alert), t0 + NOTIFY_QUIET_MS + 1),
        1
    );
    assert_eq!(notify_sink.posted().len(), 2);

    // Clicking the notification brings Normie back from hidden/Settings and opens the target Thread.
    app.on_window_closed();
    app.settings_open = true;
    assert!(app.open_split("other", None));
    assert!(app.window_hidden);

    assert!(app.on_notification_clicked(&key_alert, None));
    assert!(!app.window_hidden);
    assert!(!app.settings_open);
    assert_eq!(app.active_split_id, "inbox");
    assert_eq!(
        app.reader.as_ref().map(|r| r.key.as_str()),
        Some(key_alert.as_str())
    );
}

#[test]
fn badge_sink_tracks_unread_count_and_notification_click_refreshes_store_threads() {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:badge@example.com";
    let key_1 = seed_inbox_thread(
        &store,
        acct,
        1,
        "t-1",
        "ada@example.com",
        "Initial Unread",
        true,
    );

    let badge_sink = Arc::new(RecordingBadgeSink::default());
    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::System)
        .unwrap()
        .with_badge_sink(badge_sink.clone());

    assert_eq!(unread_badge_count(&app.all_rows), 1);
    assert_eq!(badge_sink.latest(), Some(1));

    // New unread thread written directly into SQLite (e.g. by background refresh).
    let key_2 = seed_inbox_thread(
        &store,
        acct,
        2,
        "t-2",
        "grace@example.com",
        "Background Synced Thread",
        true,
    );
    app.refresh_inbox().unwrap();
    assert_eq!(badge_sink.latest(), Some(2));

    // Marking one Done decrements the badge count.
    app.select_index(0, None);
    app.mark_selected_done(None);
    assert_eq!(badge_sink.latest(), Some(1));

    // Seed a 3rd thread into Store without calling refresh_inbox() yet;
    // tapping its notification still deep-links straight to its Reader.
    let key_3 = seed_inbox_thread(
        &store,
        acct,
        3,
        "t-3",
        "lin@example.com",
        "Cold Synced Notification",
        true,
    );
    assert!(app.on_notification_clicked(&key_3, None));
    assert_eq!(
        app.reader.as_ref().map(|r| r.key.as_str()),
        Some(key_3.as_str())
    );
    assert!(app.all_rows.iter().any(|r| r.key == key_3));
    assert!(
        app.all_rows
            .iter()
            .any(|r| r.key == key_2 || r.key == key_1)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn settings_general_launch_at_login_toggles_and_surfaces_approval_state() {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    let backend_init = Arc::clone(&backend);
    let settings_path = tmp.dir.join("settings.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();

    let mut rt = App::new(app_spec(|| unreachable!()))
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
            .unwrap()
            .with_login_item_backend(backend_init)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    rt.try_click("settings-open-btn").unwrap();
    rt.try_click("settings-tab-general").unwrap();
    assert_eq!(rt.state.settings_tab, SettingsTab::General);
    assert!(rt.find("settings-launch-at-login").is_some());
    assert_eq!(rt.state.login_item_status, LoginItemStatus::Disabled);

    // Toggle ON -> Enabled
    rt.try_click("settings-launch-at-login").unwrap();
    assert_eq!(rt.state.login_item_status, LoginItemStatus::Enabled);
    assert_eq!(backend.current_status(), LoginItemStatus::Enabled);

    // Toggle OFF -> Disabled
    rt.try_click("settings-launch-at-login").unwrap();
    assert_eq!(rt.state.login_item_status, LoginItemStatus::Disabled);
    assert_eq!(backend.current_status(), LoginItemStatus::Disabled);

    // RequiresApproval surfaces the System Settings button and invokes open_settings()
    backend.set_next_enable_result(Ok(LoginItemStatus::RequiresApproval));
    rt.try_click("settings-launch-at-login").unwrap();
    assert_eq!(
        rt.state.login_item_status,
        LoginItemStatus::RequiresApproval
    );
    assert!(rt.find("settings-login-open-system").is_some());
    rt.try_click("settings-login-open-system").unwrap();
    assert_eq!(backend.open_settings_calls(), 1);

    // Unsupported/error surfaces a note without panicking
    backend.set_next_enable_result(Err(LoginItemError::Unsupported(
        "needs Normie.app bundle".to_string(),
    )));
    rt.state.login_item_status = LoginItemStatus::NotFound;
    rt.try_click("settings-launch-at-login").unwrap();
    assert!(
        rt.state
            .login_item_note
            .as_deref()
            .is_some_and(|n| n.contains("Normie.app")),
        "expected explanatory note on Unsupported error, got {:?}",
        rt.state.login_item_note
    );
}

#[cfg(target_os = "macos")]
#[test]
fn startup_enables_launch_at_login_by_default_when_packaged_and_preserves_explicit_disable() {
    use normie_core::config::load_settings_or_default;

    let tmp = TempDir::new();
    let settings_path = tmp.dir.join("settings.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();

    // 1. Unpackaged launch leaves login item disabled.
    let unpackaged_backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    let mut unpackaged_app = NormieApp::with_config(
        Store::open(&tmp.db).unwrap(),
        Vec::new(),
        Appearance::default(),
        ColorMode::System,
        "normie".to_string(),
        Some(settings_path.clone()),
        themes_dir.clone(),
    )
    .unwrap()
    .with_login_item_backend(
        Arc::clone(&unpackaged_backend) as Arc<dyn normie_app::shell::LoginItemBackend>
    );
    unpackaged_app.sync_launch_at_login_on_startup(false);
    assert_eq!(unpackaged_app.login_item_status, LoginItemStatus::Disabled);
    assert_eq!(
        unpackaged_backend.current_status(),
        LoginItemStatus::Disabled
    );

    // 2. First packaged launch with no launchAtLogin preference enables launch at login by default.
    let first_backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    let first_backend_init = Arc::clone(&first_backend);
    let store1 = Store::open(&tmp.db).unwrap();
    let sp1 = settings_path.clone();
    let td1 = themes_dir.clone();
    let mut rt1 = App::new(app_spec(|| unreachable!()))
        .init(move || {
            let mut app = NormieApp::with_config(
                store1,
                Vec::new(),
                Appearance::default(),
                ColorMode::System,
                "normie".to_string(),
                Some(sp1),
                td1,
            )
            .unwrap()
            .with_login_item_backend(first_backend_init);
            app.sync_launch_at_login_on_startup(true);
            app
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt1.frame(0.0);
    assert_eq!(rt1.state.login_item_status, LoginItemStatus::Enabled);
    assert_eq!(first_backend.current_status(), LoginItemStatus::Enabled);

    // 3. User disables Launch at Login in Settings -> persisted to settings.json.
    rt1.try_click("settings-open-btn").unwrap();
    rt1.try_click("settings-tab-general").unwrap();
    rt1.try_click("settings-launch-at-login").unwrap();
    assert_eq!(rt1.state.login_item_status, LoginItemStatus::Disabled);
    assert_eq!(first_backend.current_status(), LoginItemStatus::Disabled);
    let persisted = load_settings_or_default(&settings_path);
    assert_eq!(persisted.launch_at_login, Some(false));

    // 4. Subsequent packaged launch honors persisted launchAtLogin = false and stays Disabled.
    let second_backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    let loaded = load_settings_or_default(&settings_path);
    let mut second_app = NormieApp::with_config(
        Store::open(&tmp.db).unwrap(),
        Vec::new(),
        loaded.appearance,
        loaded.color_mode,
        loaded.theme,
        Some(settings_path.clone()),
        themes_dir.clone(),
    )
    .unwrap()
    .with_launch_at_login(loaded.launch_at_login)
    .with_login_item_backend(
        Arc::clone(&second_backend) as Arc<dyn normie_app::shell::LoginItemBackend>
    );
    second_app.sync_launch_at_login_on_startup(true);
    assert_eq!(second_app.login_item_status, LoginItemStatus::Disabled);
    assert_eq!(second_backend.current_status(), LoginItemStatus::Disabled);

    // 5. Benign error on packaged startup does not fail or surface an error banner.
    let err_backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    err_backend.set_next_enable_result(Err(LoginItemError::Unsupported(
        "benign startup refusal".to_string(),
    )));
    let mut err_app = NormieApp::with_config(
        Store::open(&tmp.db).unwrap(),
        Vec::new(),
        Appearance::default(),
        ColorMode::System,
        "normie".to_string(),
        None,
        themes_dir,
    )
    .unwrap()
    .with_login_item_backend(err_backend);
    err_app.sync_launch_at_login_on_startup(true);
    assert_eq!(err_app.login_item_status, LoginItemStatus::Disabled);
    assert!(err_app.login_item_note.is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn tray_events_reopen_window_refresh_menu_and_background_scheduler_runs_while_window_closed() {
    use normie_core::domain::{Address, OutgoingMessage};
    use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
    use normie_sync::scheduler::{MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent};
    use normie_sync::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};

    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:me@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(acct, &["me@example.com".to_string()])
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

    let snooze_key = seed_inbox_thread(
        &store,
        acct,
        20,
        "t-snooze",
        "friend@example.com",
        "Wake while hidden",
        true,
    );

    let tray_sink = Arc::new(RecordingTraySink::default());
    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::System)
        .unwrap()
        .with_tray_sink(tray_sink.clone());

    // Snooze the Thread so it leaves the active Unified Inbox (tray unread count drops to 0).
    let now_ms = normie_core::current_epoch_ms();
    assert!(app.snooze_thread(&snooze_key, now_ms + 150, None));
    assert_eq!(app.tray_unread_count(), 0);
    assert_eq!(tray_sink.latest_title(), "");

    // Close the main window (keep_running hides it without stopping background work).
    app.on_window_closed();
    assert!(app.window_hidden);

    // Queue an Outbox Send Later job due immediately while window is closed.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();

    let _guard = rt.enter();
    let smtp_srv = rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::None,
        }))
        .unwrap();

    store
        .enqueue_outbox(
            &OutgoingMessage {
                account_id: acct.to_string(),
                from: Address {
                    name: Some("Me".to_string()),
                    address: "me@example.com".to_string(),
                },
                to: vec![Address {
                    name: None,
                    address: "peer@example.com".to_string(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Sent while hidden".to_string(),
                body: "Hello from background".to_string(),
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
                remind_at: None,
            },
            "<bg-outbox@example.com>",
            now_ms + 80,
            now_ms,
        )
        .unwrap();

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        acct,
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: smtp_srv.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: std::time::Duration::from_secs(5),
        })),
    );

    let events = Arc::new(std::sync::Mutex::new(Vec::<SchedulerEvent>::new()));
    let events_cb = Arc::clone(&events);
    let sched = Arc::new(
        Scheduler::new(store.clone(), router, SchedulerConfig::default()).with_event_callback(
            Arc::new(move |ev| {
                events_cb.lock().unwrap().push(ev);
            }),
        ),
    );
    let sched_handle = sched.spawn();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        let woke = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SchedulerEvent::SnoozeWoke { .. }));
        let sent = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SchedulerEvent::OutboxSent { .. }));
        if woke && sent {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SchedulerEvent::SnoozeWoke { .. })),
        "Snooze job must wake while main window is closed"
    );
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SchedulerEvent::OutboxSent { .. })),
        "Outbox job must send while main window is closed"
    );
    let received_len = rt.block_on(async { smtp_srv.state().lock().await.received.len() });
    assert_eq!(received_len, 1);
    assert!(store.list_outbox().unwrap().is_empty());

    // Refreshing inbox updates the live tray unread badge to 1 while window is still hidden.
    app.refresh_inbox().unwrap();
    assert!(app.window_hidden);
    assert_eq!(app.tray_unread_count(), 1);
    assert_eq!(tray_sink.latest_title(), "1");

    // Clicking "Show Normie" or activating the tray reopens the main window.
    app.handle_tray_event(TrayEvent::Menu("tray.show".to_string()), None);
    assert!(!app.window_hidden);

    rt.block_on(sched_handle.stop());
}

#[test]
fn scheduled_notification_reconciliation_caps_at_64_nearest_and_tracks_diffs() {
    use normie_app::shell::reconcile_scheduled_notifications;
    use normie_core::domain::ThreadAction;

    assert_eq!(MAX_IOS_SCHEDULED_NOTIFICATIONS, 64);

    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:cap64@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "cap64@example.com")
        .unwrap();
    store
        .set_identities(acct, &["cap64@example.com".to_string()])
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

    let base_ms = normie_core::current_epoch_ms() + 600_000;

    // Seed 45 snoozes + 35 reminders = 80 active future items with staggered due times.
    // Even indices -> Snooze, odd indices (or >= 45) -> Reminder.
    let mut keys = Vec::new();
    for i in 0..80u32 {
        let tid = format!("t-{i:03}");
        let key = seed_inbox_thread(
            &store,
            acct,
            100 + i,
            &tid,
            if i < 45 {
                "sender@example.com"
            } else {
                "cap64@example.com"
            },
            &format!("Alert {i:03}"),
            false,
        );
        keys.push((i, key));
    }

    for (i, key) in &keys {
        let due_ms = base_ms + i64::from(*i) * 60_000;
        if *i < 45 {
            store
                .record_action(key, &ThreadAction::Snooze { until: due_ms }, base_ms, 0)
                .unwrap();
        } else {
            let msg_id = format!("<m-{}@example.com>", 100 + i);
            store.upsert_reminder(acct, &msg_id, due_ms).unwrap();
        }
    }

    let sink = RecordingScheduledNotificationSink::default();
    let desired = reconcile_scheduled_notifications(&store, base_ms - 1_000, &sink).unwrap();
    assert_eq!(desired.len(), 64);

    let pending = sink.pending();
    assert_eq!(pending.len(), 64);
    assert_eq!(pending.first().unwrap().due_at_ms, base_ms);
    assert_eq!(pending.last().unwrap().due_at_ms, base_ms + 63 * 60_000);
    assert!(
        pending
            .iter()
            .filter(|n| n.kind == ScheduledNotificationKind::Snooze)
            .count()
            == 45
    );
    assert!(
        pending
            .iter()
            .filter(|n| n.kind == ScheduledNotificationKind::Reminder)
            .count()
            == 19
    );

    // Reconciling again with no changes produces an empty diff.
    reconcile_scheduled_notifications(&store, base_ms - 1_000, &sink).unwrap();
    let noop_diff = sink.last_diff().unwrap();
    assert!(noop_diff.remove_ids.is_empty());
    assert!(noop_diff.upsert.is_empty());

    // Add a new Snooze nearer than all 64 (base_ms - 500): it must enter top-64 and evict #63.
    let evicted_id = pending[63].id.clone();
    let urgent_key = seed_inbox_thread(
        &store,
        acct,
        999,
        "t-urgent",
        "boss@example.com",
        "Urgent Wake",
        true,
    );
    store
        .record_action(
            &urgent_key,
            &ThreadAction::Snooze {
                until: base_ms - 500,
            },
            base_ms,
            0,
        )
        .unwrap();

    reconcile_scheduled_notifications(&store, base_ms - 1_000, &sink).unwrap();
    let diff = sink.last_diff().unwrap();
    assert_eq!(diff.remove_ids, vec![evicted_id.clone()]);
    assert_eq!(diff.upsert.len(), 1);
    assert_eq!(diff.upsert[0].due_at_ms, base_ms - 500);
    assert_eq!(
        diff.upsert[0].thread_key.as_deref(),
        Some(urgent_key.as_str())
    );

    let updated = sink.pending();
    assert_eq!(updated.len(), 64);
    assert_eq!(updated[0].due_at_ms, base_ms - 500);
    assert!(!updated.iter().any(|n| n.id == evicted_id));
}

#[test]
fn triage_mutations_outbox_reminder_undo_and_sync_reconcile_scheduled_notifications() {
    use normie_core::domain::Account;
    use normie_sync::sync_engine::AccountSyncStatus;

    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:triage@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "triage@example.com")
        .unwrap();
    store
        .set_identities(acct, &["triage@example.com".to_string()])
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

    let key_snooze = seed_inbox_thread(
        &store,
        acct,
        1,
        "t-snz",
        "ada@example.com",
        "Snooze Me",
        true,
    );
    let key_sent = seed_inbox_thread(
        &store,
        acct,
        2,
        "t-sent",
        "triage@example.com",
        "Sent Follow-up",
        false,
    );

    let sched_sink = Arc::new(RecordingScheduledNotificationSink::default());
    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::System)
        .unwrap()
        .with_accounts(vec![Account {
            id: acct.to_string(),
            kind: AccountKind::Gmail,
            email: "triage@example.com".to_string(),
            status: normie_core::domain::AccountStatus::Connected,
            identities: Vec::new(),
        }])
        .with_scheduled_notification_sink(sched_sink.clone());

    let future_base = normie_core::current_epoch_ms() + 120_000;

    // 1. Snooze -> schedules Snooze notification with thread_key payload.
    assert!(app.snooze_thread(&key_snooze, future_base + 10_000, None));
    let pending = sched_sink.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, ScheduledNotificationKind::Snooze);
    assert_eq!(pending[0].thread_key.as_deref(), Some(key_snooze.as_str()));

    // 2. Undo snooze -> removes Snooze notification.
    assert!(app.undo_last(None));
    assert!(sched_sink.pending().is_empty());

    // 3. Re-snooze then unsnooze_selected -> schedules then removes.
    assert!(app.snooze_thread(&key_snooze, future_base + 15_000, None));
    assert_eq!(sched_sink.pending().len(), 1);
    assert!(app.open_split("snoozed", None));
    assert!(app.unsnooze_selected(None));
    assert!(sched_sink.pending().is_empty());

    // 4. set_thread_reminder -> schedules Reminder notification with thread_key payload.
    assert!(app.set_thread_reminder(
        acct,
        "t-sent",
        "<m-2@example.com>",
        future_base + 20_000,
        None,
    ));
    let pending = sched_sink.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, ScheduledNotificationKind::Reminder);
    assert_eq!(pending[0].thread_key.as_deref(), Some(key_sent.as_str()));

    // 5. Enqueue Outbox send with remind_at via Composer -> schedules Outbox Reminder; undo_outbox_send removes it.
    app.open_compose_new(None);
    {
        let c = app.composer_mut();
        c.to.input = rune::TextEdit::new("grace@example.com");
        c.subject = rune::TextEdit::new("Outbox With Reminder");
        c.body = rune::TextEdit::new("Ping soon");
        c.remind_at = Some(future_base + 5_000);
    }
    assert!(app.send_composer_at(Some(future_base + 1_000), None));
    assert_eq!(sched_sink.pending().len(), 2);
    assert!(
        sched_sink
            .pending()
            .iter()
            .any(|n| n.body == "Outbox With Reminder" && n.due_at_ms == future_base + 5_000)
    );
    assert!(app.undo_outbox_send(None, None));
    assert_eq!(sched_sink.pending().len(), 1);

    // 6. Firing the reminder (via Store + on_reminder_fired) and completing sync reconciles it out.
    store.fire_reminders(future_base + 25_000).unwrap();
    app.on_reminder_fired(acct, "t-sent");
    assert!(sched_sink.pending().is_empty());

    // 7. Direct SQLite snooze followed by sync completion (Idle) reconciles into sink.
    store
        .record_action(
            &key_snooze,
            &normie_core::domain::ThreadAction::Snooze {
                until: future_base + 30_000,
            },
            future_base,
            0,
        )
        .unwrap();
    app.set_sync_status(acct, AccountSyncStatus::Idle);
    assert_eq!(sched_sink.pending().len(), 1);
}
