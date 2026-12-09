use normie_core::domain::AccountKind;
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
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
