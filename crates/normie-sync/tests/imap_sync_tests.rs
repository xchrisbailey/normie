use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::{AccountKind, LabelSet, MailboxRole, ThreadAction};
use normie_core::store::Store;
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider, default_tls_config,
};
use normie_sync::mock_imap::MockImapServer;
use normie_sync::provider::{AsyncMailProvider, server_query};
use normie_sync::sync_engine::{AccountSyncStatus, SyncEngine, SyncEngineConfig, SyncObserver};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDb {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-imap-sync-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn sample_rfc5322(
    from: &str,
    to: &str,
    subject: &str,
    date_header: &str,
    msg_id: &str,
    body: &str,
) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {date_header}\r\nMessage-ID: {msg_id}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

#[test]
fn builds_rustls_platform_verifier_config() {
    let cfg = default_tls_config().expect("rustls platform verifier config should build");
    assert!(!cfg.alpn_protocols.iter().any(|p| p == b"h2"));
}

#[tokio::test]
async fn end_to_end_gmail_initial_sync_condstore_uid_diff_and_live_idle() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let raw1 = sample_rfc5322(
        "Ada Lovelace <ada@example.com>",
        "me@gmail.com",
        "Analytical Engine",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<m1@example.com>",
        "First note body.",
    );
    let raw2 = sample_rfc5322(
        "Grace Hopper <grace@example.com>",
        "me@gmail.com",
        "Compiler Notes",
        "Tue, 08 Dec 2026 12:05:00 +0000",
        "<m2@example.com>",
        "Second note body.",
    );

    let uid1 = server
        .deliver_message(
            "[Gmail]/All Mail",
            raw1,
            vec![],
            vec!["\\Inbox".to_string(), "Work".to_string()],
            Some(9001),
            base_ms,
        )
        .await;
    let uid2 = server
        .deliver_message(
            "[Gmail]/All Mail",
            raw2,
            vec!["\\Seen".to_string()],
            vec!["\\Inbox".to_string()],
            Some(9002),
            base_ms + 1000,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "gmail:me@gmail.com".to_string();

    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider(
            "test-oauth-token".to_string(),
        ))),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let statuses = Arc::new(Mutex::new(Vec::<AccountSyncStatus>::new()));
    let inbox_events = Arc::new(AtomicUsize::new(0));
    let observer = SyncObserver {
        on_status: {
            let statuses = Arc::clone(&statuses);
            Arc::new(move |_acct, st| {
                statuses.lock().unwrap().push(st);
            })
        },
        on_inbox_changed: {
            let inbox_events = Arc::clone(&inbox_events);
            Arc::new(move |_acct| {
                inbox_events.fetch_add(1, Ordering::Relaxed);
            })
        },
        ..SyncObserver::default()
    };

    let provider = Box::new(ImapProvider::new(cfg));
    let engine = SyncEngine::new(
        SyncEngineConfig {
            account_id: acct_id.clone(),
            kind: AccountKind::Gmail,
            email: "me@gmail.com".to_string(),
            identities: vec!["me@gmail.com".to_string()],
            window_days: 90,
            body_batch: 25,
            poll_interval: Duration::from_secs(60),
            debounce: Duration::from_millis(40),
            draft_debounce: Duration::from_millis(100),
            backoff_base: Duration::from_millis(50),
        },
        provider,
        store.clone(),
        observer,
    );

    engine.start().await.unwrap();
    assert!(engine.provider_caps().labels);
    assert!(engine.provider_caps().condstore);
    assert!(!engine.provider_caps().qresync);

    // 1. Initial sync
    engine.sync_once().await.unwrap();
    let rows = store.unified_inbox(50).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].thread_key, "9002");
    assert!(!rows[0].unread);
    assert_eq!(rows[0].snippet, "Second note body.");
    assert_eq!(rows[1].thread_key, "9001");
    assert!(rows[1].unread);
    assert_eq!(rows[1].snippet, "First note body.");
    assert_eq!(rows[1].tags.labels, vec!["Work".to_string()]);

    // 2. CONDSTORE incremental flag change
    server
        .update_flags(
            "[Gmail]/All Mail",
            uid1,
            vec!["\\Seen".to_string(), "\\Flagged".to_string()],
            None,
        )
        .await;
    engine.sync_once().await.unwrap();
    let rows_after_flags = store.unified_inbox(50).unwrap();
    let t1 = rows_after_flags
        .iter()
        .find(|r| r.thread_key == "9001")
        .unwrap();
    assert!(!t1.unread);
    assert!(t1.starred);
    let cmds = server.recorded_commands().await;
    assert!(
        cmds.iter().any(|c| c.contains("CHANGEDSINCE")),
        "expected CONDSTORE CHANGEDSINCE command, got: {cmds:?}"
    );

    // 3. UID diffing for deletions (QRESYNC absent)
    server.expunge_uid("[Gmail]/All Mail", uid2).await;
    engine.sync_once().await.unwrap();
    let rows_after_del = store.unified_inbox(50).unwrap();
    assert_eq!(rows_after_del.len(), 1);
    assert_eq!(rows_after_del[0].thread_key, "9001");

    // 4. Live IDLE arrival
    let handle = Arc::new(engine).spawn_live();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let raw3 = sample_rfc5322(
        "Alan Turing <alan@example.com>",
        "me@gmail.com",
        "IDLE Delivery",
        "Tue, 08 Dec 2026 12:10:00 +0000",
        "<m3@example.com>",
        "Arrived over IDLE.",
    );
    server
        .deliver_message(
            "[Gmail]/All Mail",
            raw3.clone(),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9003),
            now_ms(),
        )
        .await;
    // Also notify INBOX (where IDLE watches) just like Gmail does when new mail arrives in Inbox.
    server
        .deliver_message(
            "INBOX",
            raw3,
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9003),
            now_ms(),
        )
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let current = store.unified_inbox(50).unwrap();
        if current
            .iter()
            .any(|r| r.thread_key == "9003" && r.snippet == "Arrived over IDLE.")
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for live IDLE delivery in SQLite; rows: {current:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    handle.stop().await;
    assert!(inbox_events.load(Ordering::Relaxed) >= 2);
    let recorded_statuses = statuses.lock().unwrap();
    assert!(recorded_statuses.contains(&AccountSyncStatus::Syncing));
    assert!(recorded_statuses.contains(&AccountSyncStatus::Idle));
}

#[tokio::test]
async fn icloud_provider_enables_qresync_and_decodes_utf7_mailbox() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@icloud.com".to_string(),
        auth: ImapAuth::Password("app-specific-pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let mut provider = ImapProvider::new(cfg);
    provider.connect().await.unwrap();
    assert!(provider.caps().qresync);
    assert!(provider.caps().condstore);
    assert!(!provider.caps().labels);

    provider.create_mailbox("Café & Tea").await.unwrap();
    let boxes = provider.list_mailboxes().await.unwrap();
    assert!(boxes.iter().any(|m| m.path == "Café & Tea"));
    provider.close().await.unwrap();

    let cmds = server.recorded_commands().await;
    assert!(
        cmds.iter().any(|c| c.contains("ENABLE QRESYNC")),
        "expected ENABLE QRESYNC command, got: {cmds:?}"
    );
}

#[tokio::test]
async fn sync_engine_emits_error_status_on_server_rejection_and_recovers() {
    let server = MockImapServer::start_gmail().await.unwrap();
    server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada <ada@example.com>",
                "me@gmail.com",
                "Recovery Test",
                "Tue, 08 Dec 2026 12:00:00 +0000",
                "<rec@example.com>",
                "Body",
            ),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(42),
            now_ms(),
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let statuses = Arc::new(Mutex::new(Vec::<AccountSyncStatus>::new()));
    let observer = SyncObserver {
        on_status: {
            let statuses = Arc::clone(&statuses);
            Arc::new(move |_acct, st| {
                statuses.lock().unwrap().push(st);
            })
        },
        on_inbox_changed: Arc::new(|_| {}),
        ..SyncObserver::default()
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new("gmail:me@gmail.com", AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        observer,
    );
    engine.start().await.unwrap();

    server
        .fail_next_select(Some("temporary mailbox busy".to_string()))
        .await;
    let err = engine.sync_once().await.unwrap_err();
    assert!(err.to_string().contains("temporary mailbox busy"));

    // Next sync succeeds and transitions back to Idle.
    engine.sync_once().await.unwrap();
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);

    let recorded = statuses.lock().unwrap();
    assert!(recorded.iter().any(
        |s| matches!(s, AccountSyncStatus::Error(msg) if msg.contains("temporary mailbox busy"))
    ));
    assert_eq!(recorded.last(), Some(&AccountSyncStatus::Idle));
}

struct ThreadedMsg<'a> {
    from: &'a str,
    to: &'a str,
    subject: &'a str,
    date_header: &'a str,
    msg_id: &'a str,
    in_reply_to: Option<&'a str>,
    references: Option<&'a str>,
    body: &'a str,
}

fn rfc5322_threaded(m: ThreadedMsg<'_>) -> Vec<u8> {
    let mut raw = format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: {}\r\n",
        m.from, m.to, m.subject, m.date_header, m.msg_id
    );
    if let Some(irt) = m.in_reply_to {
        raw.push_str(&format!("In-Reply-To: {irt}\r\n"));
    }
    if let Some(refs) = m.references {
        raw.push_str(&format!("References: {refs}\r\n"));
    }
    raw.push_str(&format!(
        "Content-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n",
        m.body
    ));
    raw.into_bytes()
}

#[tokio::test]
async fn icloud_folder_only_sync_threading_sent_archive_trash_and_copy_expunge_moves() {
    let server = MockImapServer::start_icloud().await.unwrap();
    server
        .add_mailbox("Work", vec!["\\HasNoChildren".to_string()])
        .await;
    server
        .add_mailbox("Personal", vec!["\\HasNoChildren".to_string()])
        .await;

    let base_ms = now_ms() - 3_600_000;
    // Out-of-order reply arrives in INBOX before parent; parent is in INBOX too, and my reply is in Sent Messages.
    let uid_reply = server
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Alice <alice@example.com>",
                to: "me@icloud.com",
                subject: "Re: Trip",
                date_header: "Tue, 08 Dec 2026 12:10:00 +0000",
                msg_id: "<trip-2@example.com>",
                in_reply_to: Some("<trip-1@example.com>"),
                references: Some("<trip-1@example.com>"),
                body: "Sounds great!",
            }),
            vec![],
            vec![],
            None,
            base_ms + 2_000,
        )
        .await;
    let uid_root = server
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Alice <alice@example.com>",
                to: "me@icloud.com",
                subject: "Trip",
                date_header: "Tue, 08 Dec 2026 12:00:00 +0000",
                msg_id: "<trip-1@example.com>",
                in_reply_to: None,
                references: None,
                body: "Want to plan a trip?",
            }),
            vec!["\\Seen".to_string()],
            vec![],
            None,
            base_ms,
        )
        .await;
    server
        .deliver_message(
            "Sent Messages",
            rfc5322_threaded(ThreadedMsg {
                from: "Me <me@icloud.com>",
                to: "alice@example.com",
                subject: "Re: Trip",
                date_header: "Tue, 08 Dec 2026 12:20:00 +0000",
                msg_id: "<trip-3@example.com>",
                in_reply_to: Some("<trip-2@example.com>"),
                references: Some("<trip-1@example.com> <trip-2@example.com>"),
                body: "Booked the cabin.",
            }),
            vec!["\\Seen".to_string()],
            vec![],
            None,
            base_ms + 3_000,
        )
        .await;
    server
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Bob <bob@example.com>",
                to: "me@icloud.com",
                subject: "Lunch",
                date_header: "Tue, 08 Dec 2026 12:30:00 +0000",
                msg_id: "<lunch-1@example.com>",
                in_reply_to: None,
                references: None,
                body: "Tacos today?",
            }),
            vec![],
            vec![],
            None,
            base_ms + 4_000,
        )
        .await;
    // Archived & trashed messages already on server before sync.
    server
        .deliver_message(
            "Archive",
            rfc5322_threaded(ThreadedMsg {
                from: "Carol <carol@example.com>",
                to: "me@icloud.com",
                subject: "Old Archive",
                date_header: "Tue, 08 Dec 2026 11:00:00 +0000",
                msg_id: "<old-arch@example.com>",
                in_reply_to: None,
                references: None,
                body: "Already done.",
            }),
            vec!["\\Seen".to_string()],
            vec![],
            None,
            base_ms - 10_000,
        )
        .await;
    server
        .deliver_message(
            "Deleted Messages",
            rfc5322_threaded(ThreadedMsg {
                from: "Spammer <spam@example.com>",
                to: "me@icloud.com",
                subject: "Old Trash",
                date_header: "Tue, 08 Dec 2026 11:05:00 +0000",
                msg_id: "<old-trash@example.com>",
                in_reply_to: None,
                references: None,
                body: "Spam.",
            }),
            vec!["\\Seen".to_string()],
            vec![],
            None,
            base_ms - 5_000,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "imap:me@icloud.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@icloud.com".to_string(),
        auth: ImapAuth::Password("app-pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct.clone(), AccountKind::Imap, "me@icloud.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();

    let caps = engine.provider_caps();
    assert!(!caps.labels);
    assert!(!caps.server_threads);
    assert!(!caps.move_cap);
    assert!(caps.qresync);
    assert!(!caps.saves_sent);

    assert_eq!(
        engine.synced_mailboxes().await,
        vec![
            "INBOX".to_string(),
            "Sent Messages".to_string(),
            "Archive".to_string(),
            "Deleted Messages".to_string(),
            "Personal".to_string(),
            "Work".to_string(),
        ]
    );
    assert_eq!(
        store.labels(&acct).unwrap(),
        LabelSet {
            moves: true,
            names: vec!["Personal".to_string(), "Work".to_string()],
        }
    );

    engine.sync_once().await.unwrap();

    // Unified inbox shows Trip (3 messages: 2 INBOX + 1 Sent Messages) and Lunch (1 message); Archive & Trash stay out of Inbox.
    let inbox = store.unified_inbox(20).unwrap();
    assert_eq!(inbox.len(), 2);
    let trip = inbox.iter().find(|r| r.subject == "Trip").unwrap().clone();
    let lunch = inbox.iter().find(|r| r.subject == "Lunch").unwrap().clone();
    assert_eq!(trip.count, 3);
    assert_eq!(lunch.count, 1);

    // Second isolated account with same Message-ID must stay separate.
    let acct2 = "imap:other@example.com";
    store
        .upsert_account(acct2, AccountKind::Imap, "other@example.com")
        .unwrap();
    store
        .set_mailboxes(
            acct2,
            &[normie_core::domain::Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .unwrap();
    let server2 = MockImapServer::start_icloud().await.unwrap();
    server2
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Alice <alice@example.com>",
                to: "other@example.com",
                subject: "Re: Trip (Other Account)",
                date_header: "Tue, 08 Dec 2026 12:15:00 +0000",
                msg_id: "<trip-4@example.com>",
                in_reply_to: Some("<trip-1@example.com>"),
                references: Some("<trip-1@example.com>"),
                body: "Copy on other account.",
            }),
            vec![],
            vec![],
            None,
            base_ms + 2_500,
        )
        .await;
    let engine2 = SyncEngine::new(
        SyncEngineConfig::new(acct2, AccountKind::Imap, "other@example.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: server2.port(),
            security: ImapSecurity::Plaintext,
            user: "other@example.com".to_string(),
            auth: ImapAuth::Password("pw".to_string()),
            saves_sent: false,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    );
    engine2.start().await.unwrap();
    engine2.sync_once().await.unwrap();
    assert_eq!(
        store
            .thread_messages(&acct, &trip.thread_key)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(store.unified_inbox(20).unwrap().len(), 3);

    // 1. Done on Trip: moves INBOX UIDs (root + reply) to Archive via COPY + \Deleted + UID EXPUNGE; leaves Sent Messages alone.
    store
        .record_action(&trip.key, &ThreadAction::Done, now_ms(), 0)
        .unwrap();
    engine.replay().await.unwrap();
    engine.sync_once().await.unwrap();

    let cmds = server.recorded_commands().await;
    assert!(cmds.iter().any(|c| c.contains("UID COPY")));
    assert!(cmds.iter().any(|c| c.contains("UID EXPUNGE")));
    assert_eq!(server.mailbox_messages("Sent Messages").await.len(), 1);
    assert_eq!(server.mailbox_messages("Archive").await.len(), 3); // Old Archive + 2 Trip INBOX msgs
    assert_eq!(
        server.mailbox_messages("INBOX").await.len(),
        1,
        "only Lunch should remain in INBOX (uids {uid_reply}, {uid_root} moved)"
    );
    assert_eq!(
        store
            .thread_row(&acct, &trip.thread_key)
            .unwrap()
            .unwrap()
            .count,
        3
    );
    assert!(
        !store
            .unified_inbox(20)
            .unwrap()
            .iter()
            .any(|r| r.key == trip.key)
    );
    assert!(
        store
            .unified_inbox(20)
            .unwrap()
            .iter()
            .any(|r| r.account_id == acct2 && r.thread_key == trip.thread_key)
    );

    // External archive on another device: deliver to INBOX, sync, then expunge from INBOX + deliver to Archive.
    let ext_raw = rfc5322_threaded(ThreadedMsg {
        from: "Dan <dan@example.com>",
        to: "me@icloud.com",
        subject: "External Archive",
        date_header: "Tue, 08 Dec 2026 12:35:00 +0000",
        msg_id: "<ext-arch@example.com>",
        in_reply_to: None,
        references: None,
        body: "Archived elsewhere.",
    });
    let ext_uid = server
        .deliver_message("INBOX", ext_raw.clone(), vec![], vec![], None, now_ms())
        .await;
    engine.sync_once().await.unwrap();
    let ext_row = store
        .unified_inbox(20)
        .unwrap()
        .into_iter()
        .find(|r| r.subject == "External Archive")
        .unwrap();
    server.expunge_uid("INBOX", ext_uid).await;
    server
        .deliver_message(
            "Archive",
            ext_raw,
            vec!["\\Seen".to_string()],
            vec![],
            None,
            now_ms(),
        )
        .await;
    engine.sync_once().await.unwrap();
    assert!(
        !store
            .unified_inbox(20)
            .unwrap()
            .iter()
            .any(|r| r.key == ext_row.key)
    );
    assert_eq!(
        store
            .thread_messages(&acct, &ext_row.thread_key)
            .unwrap()
            .len(),
        1
    );

    // 2. Single-Label transitions on Lunch: INBOX -> Work -> Personal (at most one Label).
    store
        .record_action(
            &lunch.key,
            &ThreadAction::Label {
                label: "Work".to_string(),
                on: true,
            },
            now_ms(),
            0,
        )
        .unwrap();
    engine.replay().await.unwrap();
    assert!(server.mailbox_messages("INBOX").await.is_empty());
    assert_eq!(server.mailbox_messages("Work").await.len(), 1);
    assert_eq!(
        store
            .thread_row(&acct, &lunch.thread_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Work".to_string()]
    );

    store
        .record_action(
            &lunch.key,
            &ThreadAction::Label {
                label: "Personal".to_string(),
                on: true,
            },
            now_ms(),
            0,
        )
        .unwrap();
    engine.replay().await.unwrap();
    assert!(server.mailbox_messages("Work").await.is_empty());
    assert_eq!(server.mailbox_messages("Personal").await.len(), 1);
    assert_eq!(
        store
            .thread_row(&acct, &lunch.thread_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Personal".to_string()]
    );

    // 3. Delete on Trip moves Archive (2 msgs) + Sent Messages (1 msg) to Deleted Messages.
    store
        .record_action(&trip.key, &ThreadAction::Delete, now_ms(), 0)
        .unwrap();
    engine.replay().await.unwrap();
    engine.sync_once().await.unwrap();
    assert!(server.mailbox_messages("Sent Messages").await.is_empty());
    assert_eq!(server.mailbox_messages("Archive").await.len(), 2); // Old Archive + External Archive
    assert_eq!(server.mailbox_messages("Deleted Messages").await.len(), 4); // Old Trash + 3 Trip msgs
}

#[tokio::test]
async fn generic_imap_discovers_fallback_roles_creates_missing_archive_and_uses_uid_move() {
    let mut initial = normie_sync::mock_imap::MockImapState::generic_imap();
    // Remove Archive initially so Done must create it on the server.
    initial.mailboxes.remove("Archive");
    let server = MockImapServer::start_with_state(initial).await.unwrap();

    let base_ms = now_ms() - 60_000;
    server
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Alice <alice@example.com>",
                to: "me@generic.example",
                subject: "Generic Thread",
                date_header: "Tue, 08 Dec 2026 12:00:00 +0000",
                msg_id: "<gen-1@example.com>",
                in_reply_to: None,
                references: None,
                body: "Hello generic IMAP.",
            }),
            vec![],
            vec![],
            None,
            base_ms,
        )
        .await;
    server
        .deliver_message(
            "INBOX",
            rfc5322_threaded(ThreadedMsg {
                from: "Bob <bob@example.com>",
                to: "me@generic.example",
                subject: "Delete Me",
                date_header: "Tue, 08 Dec 2026 12:05:00 +0000",
                msg_id: "<gen-2@example.com>",
                in_reply_to: None,
                references: None,
                body: "Delete via UID MOVE.",
            }),
            vec![],
            vec![],
            None,
            base_ms + 1_000,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "imap:me@generic.example";
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@generic.example".to_string(),
        auth: ImapAuth::Password("secret".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct, AccountKind::Imap, "me@generic.example"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();
    assert!(engine.provider_caps().move_cap);
    assert!(!engine.provider_caps().qresync);

    let boxes = store.mailboxes(acct).unwrap();
    assert_eq!(
        boxes.iter().find(|m| m.path == "Sent").and_then(|m| m.role),
        Some(MailboxRole::Sent)
    );
    assert_eq!(
        boxes
            .iter()
            .find(|m| m.path == "Trash")
            .and_then(|m| m.role),
        Some(MailboxRole::Trash)
    );
    assert_eq!(
        boxes.iter().find(|m| m.path == "Work").and_then(|m| m.role),
        None
    );

    engine.sync_once().await.unwrap();
    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox.len(), 2);
    let gen_row = inbox
        .iter()
        .find(|r| r.subject == "Generic Thread")
        .unwrap()
        .clone();
    let del_row = inbox
        .iter()
        .find(|r| r.subject == "Delete Me")
        .unwrap()
        .clone();

    // Done creates missing Archive and uses UID MOVE.
    store
        .record_action(&gen_row.key, &ThreadAction::Done, now_ms(), 0)
        .unwrap();
    engine.replay().await.unwrap();
    assert!(
        engine
            .synced_mailboxes()
            .await
            .contains(&"Archive".to_string())
    );
    assert_eq!(server.mailbox_messages("Archive").await.len(), 1);

    // Delete uses UID MOVE to Trash.
    store
        .record_action(&del_row.key, &ThreadAction::Delete, now_ms(), 0)
        .unwrap();
    engine.replay().await.unwrap();
    assert_eq!(server.mailbox_messages("Trash").await.len(), 1);
    assert!(server.mailbox_messages("INBOX").await.is_empty());

    let cmds = server.recorded_commands().await;
    assert!(
        cmds.iter()
            .any(|c| c.contains("CREATE") && c.contains("Archive"))
    );
    assert!(cmds.iter().any(|c| c.contains("UID MOVE")));
}

#[tokio::test]
async fn server_search_uses_x_gm_raw_on_gmail_and_pulls_older_archived_mail_into_sqlite() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let now = now_ms();
    let old_ms = now - 150 * 86_400_000; // 150 days old -> outside 90-day sync window

    // Recent message inside sync window
    server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada Lovelace <ada@example.com>",
                "me@gmail.com",
                "Recent Phoenix Sync",
                "Tue, 08 Dec 2026 12:00:00 +0000",
                "<recent-phx@example.com>",
                "Current sprint notes.",
            ),
            vec!["\\Seen".to_string()],
            vec!["\\Inbox".to_string()],
            Some(5001),
            now - 3_600_000,
        )
        .await;

    // Older archived message outside 90-day sync window
    server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada Lovelace <ada@example.com>",
                "me@gmail.com",
                "2025 Charter",
                "Mon, 01 Jun 2025 10:00:00 +0000",
                "<old-phx@example.com>",
                "Historical project phoenix archive.",
            ),
            vec![],
            vec!["Archive".to_string()],
            Some(5002),
            old_ms,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "gmail:me@gmail.com";
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    // Only the recent message is in SQLite before server search
    assert_eq!(store.search("from:ada phoenix", None, 20).unwrap().len(), 1);

    let sq = server_query("from:ada phoenix").unwrap();
    let fetched = engine.search_server(&sq).await.unwrap();
    assert_eq!(fetched, 1);

    let cmds = server.recorded_commands().await;
    assert!(
        cmds.iter().any(|c| c.contains("X-GM-RAW")),
        "expected Gmail X-GM-RAW command, got: {cmds:?}"
    );

    // Local search now merges the older archived Thread pulled from server
    let merged = store.search("from:ada phoenix", None, 20).unwrap();
    assert_eq!(merged.len(), 2);
    assert!(merged.iter().any(|r| r.thread_key == "5002"));
    assert!(merged.iter().any(|r| r.thread_key == "5001"));
}

#[tokio::test]
async fn server_search_uses_standard_uid_search_on_generic_imap_and_merges_older_mail() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let now = now_ms();
    let old_ms = 1_735_689_600_000; // 2025-01-01T00:00:00Z, well before 90-day window

    server
        .deliver_message(
            "INBOX",
            sample_rfc5322(
                "Grace Hopper <grace@example.com>",
                "me@icloud.com",
                "Recent Compiler Note",
                "Tue, 08 Dec 2026 12:00:00 +0000",
                "<ic-new@example.com>",
                "Recent body.",
            ),
            vec!["\\Seen".to_string()],
            vec![],
            None,
            now - 3_600_000,
        )
        .await;

    server
        .deliver_message(
            "Archive",
            sample_rfc5322(
                "Grace Hopper <grace@example.com>",
                "me@icloud.com",
                "Legacy COBOL Report",
                "Wed, 01 Jan 2025 12:00:00 +0000",
                "<ic-old@example.com>",
                "Deep archive COBOL analysis.",
            ),
            vec![],
            vec![],
            None,
            old_ms,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "imap:me@icloud.com";
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@icloud.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let mut provider = ImapProvider::new(cfg);
    provider.connect().await.unwrap();
    store
        .upsert_account(acct_id, AccountKind::Imap, "me@icloud.com")
        .unwrap();

    let sq = server_query("from:grace subject:COBOL is:unread before:2025-06-01").unwrap();
    let fetched = provider.search_server(acct_id, &store, &sq).await.unwrap();
    assert_eq!(fetched, 1);

    let cmds = server.recorded_commands().await;
    assert!(
        !cmds.iter().any(|c| c.contains("X-GM-RAW")),
        "generic IMAP must not send X-GM-RAW, got: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| {
            c.contains("UID SEARCH")
                && c.contains("FROM")
                && c.contains("SUBJECT")
                && c.contains("UNSEEN")
                && c.contains("BEFORE")
        }),
        "expected structured IMAP UID SEARCH command, got: {cmds:?}"
    );

    let results = store
        .search(
            "from:grace subject:COBOL is:unread before:2025-06-01",
            None,
            20,
        )
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].subject, "Legacy COBOL Report");
    assert!(results[0].snippet.contains("Deep archive COBOL analysis"));
}

#[tokio::test]
async fn sync_observer_emits_arrived_threads_only_after_initial_sync() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let cur_ms = now_ms();
    let initial_raw = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@gmail.com",
        "Initial thread",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<init-1@example.com>",
        "Initial body",
    );
    server
        .deliver_message(
            "[Gmail]/All Mail",
            initial_raw,
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9101),
            cur_ms - 5_000,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "gmail:me@gmail.com".to_string();
    let arrived = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let observer = SyncObserver {
        on_arrived_threads: {
            let arrived = Arc::clone(&arrived);
            Arc::new(move |keys| {
                arrived.lock().unwrap().push(keys);
            })
        },
        ..SyncObserver::default()
    };

    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        observer,
    );

    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();
    assert!(
        arrived.lock().unwrap().is_empty(),
        "initial sync must not emit arrived_threads"
    );

    // Deliver a fresh message after initial sync (with current RFC 2822 Date header).
    let fresh_date = chrono::DateTime::from_timestamp_millis(now_ms())
        .unwrap()
        .to_rfc2822();
    let fresh_raw = sample_rfc5322(
        "Grace <grace@example.com>",
        "me@gmail.com",
        "Fresh arrival",
        &fresh_date,
        "<fresh-2@example.com>",
        "Fresh body",
    );
    server
        .deliver_message(
            "[Gmail]/All Mail",
            fresh_raw,
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9102),
            cur_ms,
        )
        .await;

    engine.sync_once().await.unwrap();
    let batches = arrived.lock().unwrap().clone();
    assert_eq!(
        batches,
        vec![vec![normie_core::domain::thread_row_key(&acct_id, "9102")]]
    );
}

#[tokio::test]
async fn gmail_quoted_labels_and_utf7_round_trip_initial_condstore_and_uid_store() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 30_000;

    let raw = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@gmail.com",
        "Quoted and UTF-7 labels",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<utf7-1@example.com>",
        "Label body",
    );
    let uid = server
        .deliver_message(
            "[Gmail]/All Mail",
            raw,
            vec![],
            vec![
                "\\Inbox".to_string(),
                "\\Important".to_string(),
                "Ads & newsletters".to_string(),
                "Café".to_string(),
                "Foo \"Bar\"".to_string(),
            ],
            Some(9201),
            base_ms,
        )
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "gmail:me@gmail.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg.clone())),
        store.clone(),
        SyncObserver::default(),
    );

    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    // Initial sync must decode \\Inbox, \\Important, and modified UTF-7 user labels.
    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].thread_key, "9201");
    assert_eq!(
        inbox[0].tags.labels,
        vec![
            "Ads & newsletters".to_string(),
            "Café".to_string(),
            "Foo \"Bar\"".to_string(),
        ]
    );

    // Server-side CONDSTORE label update (remove \Inbox, add another UTF-7 label).
    server
        .update_flags(
            "[Gmail]/All Mail",
            uid,
            vec![],
            Some(vec!["R&D / Café".to_string()]),
        )
        .await;
    engine.sync_once().await.unwrap();
    assert!(store.unified_inbox(10).unwrap().is_empty());

    // Client-side UID STORE (+X-GM-LABELS.SILENT / -X-GM-LABELS.SILENT) round-trip.
    let mut direct = ImapProvider::new(cfg);
    direct.connect().await.unwrap();
    direct
        .edit(
            "[Gmail]/All Mail",
            &[uid],
            &normie_core::domain::MessageEdit {
                add_flags: None,
                remove_flags: None,
                add_labels: Some(vec!["\\Inbox".to_string(), "Ads & newsletters".to_string()]),
                remove_labels: Some(vec!["R&D / Café".to_string()]),
                move_to: None,
            },
        )
        .await
        .unwrap();
    direct.close().await.unwrap();

    engine.sync_once().await.unwrap();
    let restored = store.unified_inbox(10).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(
        restored[0].tags.labels,
        vec!["Ads & newsletters".to_string()]
    );
}

#[tokio::test]
async fn icloud_qresync_idle_vanished_triggers_immediate_sync() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let base_ms = now_ms() - 10_000;

    let raw = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@icloud.com",
        "External Delete Test",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<icloud-vanish-1@example.com>",
        "Delete me from another device.",
    );
    let uid = server
        .deliver_message("INBOX", raw, vec![], vec![], None, base_ms)
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "icloud:me@icloud.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@icloud.com".to_string(),
        auth: ImapAuth::Password("app-pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let mut engine_cfg = SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@icloud.com");
    engine_cfg.poll_interval = Duration::from_secs(60);
    engine_cfg.debounce = Duration::from_millis(50);

    let engine = Arc::new(SyncEngine::new(
        engine_cfg,
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    ));
    let handle = Arc::clone(&engine).spawn_live();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if store.unified_inbox(10).unwrap().len() == 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "initial iCloud sync did not populate INBOX in time"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Give IDLE watcher a brief moment to enter IDLE, then expunge on server (emits * VANISHED).
    tokio::time::sleep(Duration::from_millis(150)).await;
    server.expunge_uid("INBOX", uid).await;

    let vanish_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if store.unified_inbox(10).unwrap().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < vanish_deadline,
            "QRESYNC * VANISHED over IDLE did not trigger sync before poll_interval"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    handle.stop().await;
}

#[tokio::test]
async fn imap_envelope_unescapes_quoted_subject_and_handles_non_uidplus_delete() {
    let mut state = normie_sync::mock_imap::MockImapState::generic_imap();
    state.capabilities.retain(|c| c != "UIDPLUS");
    let server = MockImapServer::start_with_state(state).await.unwrap();
    let base_ms = now_ms() - 10_000;

    let raw = sample_rfc5322(
        "\"Ada \\\"Countess\\\" Lovelace\" <ada@example.com>",
        "me@example.com",
        "Re: \"Quarterly\" Review",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<env-quote-1@example.com>",
        "Quoted envelope body.",
    );
    let uid = server
        .deliver_message("INBOX", raw, vec![], vec![], None, base_ms)
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "imap:me@example.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@example.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@example.com"),
        Box::new(ImapProvider::new(cfg.clone())),
        store.clone(),
        SyncObserver::default(),
    );

    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].subject, r#"Re: "Quarterly" Review"#);
    assert_eq!(inbox[0].from, r#"Ada "Countess" Lovelace"#);

    // Non-UIDPLUS delete_messages falls back to EXPUNGE cleanly.
    let mut direct = ImapProvider::new(cfg);
    direct.connect().await.unwrap();
    direct.delete_messages("INBOX", &[uid]).await.unwrap();
    direct.close().await.unwrap();
    assert!(server.mailbox_uids("INBOX").await.is_empty());
}

#[tokio::test]
async fn sync_inbox_delta_replays_pending_syncs_only_inbox_headers_without_bodies() {
    let server = MockImapServer::start_generic_imap().await.unwrap();
    let base_ms = now_ms() - 30_000;

    let raw_inbox1 = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@example.com",
        "Inbox Header Only 1",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<delta-1@example.com>",
        "Body 1 should not be fetched during delta.",
    );
    let raw_archive = sample_rfc5322(
        "Grace <grace@example.com>",
        "me@example.com",
        "Archive Ignored",
        "Tue, 08 Dec 2026 12:01:00 +0000",
        "<delta-arch@example.com>",
        "Archive body.",
    );
    let uid_1 = server
        .deliver_message("INBOX", raw_inbox1, vec![], vec![], None, base_ms)
        .await;
    server
        .deliver_message("Archive", raw_archive, vec![], vec![], None, base_ms + 500)
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "imap:me@example.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@example.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@example.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );

    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

    // 1. Initial delta sync: headers only for INBOX, no Archive sync, no body fetches.
    let first = engine.sync_inbox_delta(&cancel_rx).await.unwrap();
    assert!(!first.canceled);
    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].subject, "Inbox Header Only 1");
    assert!(store.mailbox_state(&acct_id, "Archive").unwrap().is_none());
    let missing_bodies = store.uids_needing_bodies(&acct_id, "INBOX", 0, 10).unwrap();
    assert_eq!(
        missing_bodies,
        vec![uid_1],
        "sync_inbox_delta must be header-only"
    );

    // 2. Queue a local Done triage + deliver a second INBOX message -> next delta replays & fetches delta.
    let key_1 = inbox[0].key.clone();
    store
        .record_action(&key_1, &ThreadAction::Done, now_ms(), 0)
        .unwrap();

    let fresh_date = chrono::DateTime::from_timestamp_millis(now_ms())
        .unwrap()
        .to_rfc2822();
    let raw_inbox2 = sample_rfc5322(
        "Lin <lin@example.com>",
        "me@example.com",
        "Inbox Delta Arrival 2",
        &fresh_date,
        "<delta-2@example.com>",
        "Body 2.",
    );
    server
        .deliver_message("INBOX", raw_inbox2, vec![], vec![], None, base_ms + 5000)
        .await;

    let second = engine.sync_inbox_delta(&cancel_rx).await.unwrap();
    assert!(!second.canceled);
    assert_eq!(second.new_mail, 1);
    assert_eq!(second.arrived_threads.len(), 1);
    assert_eq!(server.mailbox_messages("Archive").await.len(), 2);
    assert_eq!(server.mailbox_messages("INBOX").await.len(), 1);

    let after = store.unified_inbox(10).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].subject, "Inbox Delta Arrival 2");
}

#[tokio::test]
async fn sync_inbox_delta_cancels_promptly_mid_flight_preserving_partial_replay_progress() {
    let server = MockImapServer::start_generic_imap().await.unwrap();
    let base_ms = now_ms() - 30_000;

    let raw1 = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@example.com",
        "First Msg",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<cancel-1@example.com>",
        "Body 1",
    );
    server
        .deliver_message("INBOX", raw1, vec![], vec![], None, base_ms)
        .await;

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "imap:me@example.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@example.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@example.com"),
        Box::new(ImapProvider::new(cfg.clone())),
        store.clone(),
        SyncObserver::default(),
    );

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let initial = engine.sync_inbox_delta(&cancel_rx).await.unwrap();
    assert!(!initial.canceled);
    let first_key = store.unified_inbox(10).unwrap()[0].key.clone();
    let state_before = store.mailbox_state(&acct_id, "INBOX").unwrap().unwrap();

    // Queue a pending Done action AND deliver a new message on the server.
    store
        .record_action(&first_key, &ThreadAction::Done, now_ms(), 0)
        .unwrap();
    let raw2 = sample_rfc5322(
        "Lin <lin@example.com>",
        "me@example.com",
        "Stalled New Msg",
        "Tue, 08 Dec 2026 12:05:00 +0000",
        "<cancel-2@example.com>",
        "Body 2",
    );
    server
        .deliver_message("INBOX", raw2, vec![], vec![], None, base_ms + 5000)
        .await;

    // Stall the server when sync_headers issues `UID FETCH 2` (after replay already succeeded!).
    let (stalled_rx, release_tx) = server.stall_next_command("UID FETCH 2").await;

    let sync_fut = engine.sync_inbox_delta(&cancel_rx);
    tokio::pin!(sync_fut);

    let outcome = tokio::select! {
        res = &mut sync_fut => panic!("sync finished before hitting stall: {res:?}"),
        _ = stalled_rx => {
            cancel_tx.send(true).unwrap();
            tokio::time::timeout(Duration::from_secs(2), &mut sync_fut)
                .await
                .expect("sync_inbox_delta must cancel promptly once expiration triggers")
                .unwrap()
        }
    };
    let _ = release_tx.send(());

    assert!(outcome.canceled, "expected outcome.canceled == true");
    // Partial progress from replay (before the stalled UID FETCH) must be preserved!
    assert_eq!(store.pending_status().unwrap().count, 0);
    assert_eq!(server.mailbox_messages("Archive").await.len(), 1);
    // Incomplete header fetch must NOT have overwritten mailbox_state.
    assert_eq!(
        store.mailbox_state(&acct_id, "INBOX").unwrap().unwrap(),
        state_before
    );
    assert!(
        !store
            .unified_inbox(10)
            .unwrap()
            .iter()
            .any(|r| r.subject == "Stalled New Msg")
    );

    // Re-running with a fresh engine & uncanceled token completes the delta sync.
    let engine2 = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@example.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    let (_cancel_tx2, cancel_rx2) = tokio::sync::watch::channel(false);
    let recovered = engine2.sync_inbox_delta(&cancel_rx2).await.unwrap();
    assert!(!recovered.canceled);
    assert_eq!(recovered.new_mail, 1);
    assert!(
        store
            .unified_inbox(10)
            .unwrap()
            .iter()
            .any(|r| r.subject == "Stalled New Msg")
    );
}

#[tokio::test]
async fn sync_once_emits_on_threads_changed_including_archived_bodies() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let server = MockImapServer::start_generic_imap().await.unwrap();
    let base_ms = now_ms() - 30_000;

    let inbox_raw = sample_rfc5322(
        "Ada <ada@example.com>",
        "me@example.com",
        "Inbox Sync Msg",
        "Tue, 08 Dec 2026 12:00:00 +0000",
        "<sync-inbox@example.com>",
        "Inbox body text",
    );
    let archive_raw = sample_rfc5322(
        "Grace <grace@example.com>",
        "me@example.com",
        "Archive Sync Msg",
        "Tue, 08 Dec 2026 12:01:00 +0000",
        "<sync-archive@example.com>",
        "Archive body text",
    );
    server
        .deliver_message("INBOX", inbox_raw, vec![], vec![], None, base_ms)
        .await;
    server
        .deliver_message(
            "Archive",
            archive_raw,
            vec!["\\Seen".to_string()],
            vec![],
            None,
            base_ms + 1_000,
        )
        .await;

    let acct_id = "imap:me@example.com".to_string();
    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@example.com".to_string(),
        auth: ImapAuth::Password("secret".to_string()),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(30),
    };

    let threads_changed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let threads_changed_cb = Arc::clone(&threads_changed);
    let observer = SyncObserver {
        on_threads_changed: Arc::new(move |keys| {
            threads_changed_cb.lock().unwrap().extend(keys);
        }),
        ..SyncObserver::default()
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id.clone(), AccountKind::Imap, "me@example.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        observer,
    );
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let emitted = threads_changed.lock().unwrap().clone();
    let inbox_key = normie_core::domain::thread_row_key(&acct_id, "<sync-inbox@example.com>");
    let archive_key = normie_core::domain::thread_row_key(&acct_id, "<sync-archive@example.com>");
    assert!(
        emitted.contains(&inbox_key),
        "expected inbox thread in on_threads_changed: {emitted:?}"
    );
    assert!(
        emitted.contains(&archive_key),
        "expected archived thread in on_threads_changed: {emitted:?}"
    );
}
