use normie_core::domain::{AccountKind, PendingStatus, ThreadAction, thread_row_key};
use normie_core::store::{DELETE_HOLD_MS, MAX_REJECTIONS, Store};
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::mock_imap::{MockFault, MockImapServer};
use normie_sync::sync_engine::{ChangeRollbackNotice, SyncEngine, SyncEngineConfig, SyncObserver};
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
            std::env::temp_dir().join(format!("normie-sync-triage-{}-{id}", std::process::id()));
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

fn sample_rfc5322(from: &str, to: &str, subject: &str, msg_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: {msg_id}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

#[tokio::test]
async fn gmail_triage_replay_and_undo_sync_to_mock_imap_server() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let uid1 = server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada <ada@example.com>",
                "me@gmail.com",
                "Replay Subject",
                "<m1@example.com>",
                "Body 1",
            ),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9101),
            base_ms,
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

    let pending_events = Arc::new(Mutex::new(Vec::<PendingStatus>::new()));
    let observer = SyncObserver {
        on_pending_changed: {
            let pe = Arc::clone(&pending_events);
            Arc::new(move |st| pe.lock().unwrap().push(st))
        },
        ..SyncObserver::default()
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        observer,
    );
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let key = thread_row_key(acct_id, "9101");

    // Star, mark Read, and mark Done -> replay to MockImapServer.
    let star = store
        .record_action(
            &key,
            &ThreadAction::Star { on: true },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();
    let read = store
        .record_action(
            &key,
            &ThreadAction::Read { on: true },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();
    let done = store
        .record_action(&key, &ThreadAction::Done, base_ms, DELETE_HOLD_MS)
        .unwrap();

    let out = engine.replay_at(base_ms + 100).await.unwrap();
    assert_eq!(out.applied, 3);
    assert!(!out.had_transient_failure);
    assert_eq!(
        store.pending_status().unwrap(),
        PendingStatus {
            count: 0,
            waiting: 0
        }
    );

    let remote = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(remote.flags.contains(&"\\Flagged".to_string()));
    assert!(remote.flags.contains(&"\\Seen".to_string()));
    assert!(!remote.labels.contains(&"\\Inbox".to_string()));

    // Undo Done -> restores local inbox and replays +\\Inbox to server.
    let undo_done = store.undo_changes(&[done.changes[0].id]).unwrap();
    assert!(undo_done.undone);
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
    let out2 = engine.replay_at(base_ms + 200).await.unwrap();
    assert_eq!(out2.applied, 1);

    let remote_after_undo = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(remote_after_undo.labels.contains(&"\\Inbox".to_string()));
    assert!(remote_after_undo.flags.contains(&"\\Flagged".to_string()));
    assert!(remote_after_undo.flags.contains(&"\\Seen".to_string()));

    // Undo Star & Read too.
    store
        .undo_changes(&[read.changes[0].id, star.changes[0].id])
        .unwrap();
    engine.replay_at(base_ms + 300).await.unwrap();
    let remote_final = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(!remote_final.flags.contains(&"\\Flagged".to_string()));
    assert!(!remote_final.flags.contains(&"\\Seen".to_string()));

    // Delete after hold expires moves message to \Trash on Gmail.
    store
        .record_action(&key, &ThreadAction::Delete, base_ms + 1_000, DELETE_HOLD_MS)
        .unwrap();
    let held_out = engine.replay_at(base_ms + 2_000).await.unwrap();
    assert_eq!(held_out.applied, 0);
    assert_eq!(
        held_out.next_send_at,
        Some(base_ms + 1_000 + DELETE_HOLD_MS)
    );

    let released_out = engine
        .replay_at(base_ms + 1_000 + DELETE_HOLD_MS + 1)
        .await
        .unwrap();
    assert_eq!(released_out.applied, 2);
    let remote_trashed = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(remote_trashed.labels.contains(&"\\Trash".to_string()));
    assert!(!remote_trashed.labels.contains(&"\\Inbox".to_string()));
}

#[tokio::test]
async fn icloud_move_and_undo_move_back_via_copyuid() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let uid1 = server
        .deliver_message(
            "INBOX",
            sample_rfc5322(
                "Bob <bob@example.com>",
                "me@icloud.com",
                "Folder Move",
                "<ic-1@icloud.com>",
                "Move me",
            ),
            vec![],
            vec![],
            None,
            base_ms,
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
        auth: ImapAuth::Password("secret".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Imap, "me@icloud.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 1);
    let key = rows[0].key.clone();

    let done = store
        .record_action(&key, &ThreadAction::Done, base_ms, DELETE_HOLD_MS)
        .unwrap();
    let out = engine.replay_at(base_ms + 100).await.unwrap();
    assert_eq!(out.applied, 1);

    assert!(server.message_snapshot("INBOX", uid1).await.is_none());
    let archive_uids = server.mailbox_uids("Archive").await;
    assert_eq!(archive_uids.len(), 1);

    // Undo Done -> moves message back from Archive to INBOX on server.
    store.undo_changes(&[done.changes[0].id]).unwrap();
    let out2 = engine.replay_at(base_ms + 200).await.unwrap();
    assert_eq!(out2.applied, 1);
    assert!(server.mailbox_uids("Archive").await.is_empty());
    assert_eq!(server.mailbox_uids("INBOX").await.len(), 1);
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
}

#[tokio::test]
async fn transient_error_retries_with_backoff_and_permanent_rejection_rolls_back_visibly() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let uid1 = server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada <ada@example.com>",
                "me@gmail.com",
                "Important Invoice",
                "<inv@example.com>",
                "Check this",
            ),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9201),
            base_ms,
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

    let rollbacks = Arc::new(Mutex::new(Vec::<ChangeRollbackNotice>::new()));
    let observer = SyncObserver {
        on_change_failed: {
            let rb = Arc::clone(&rollbacks);
            Arc::new(move |n| rb.lock().unwrap().push(n))
        },
        ..SyncObserver::default()
    };

    let mut eng_cfg = SyncEngineConfig::new(acct_id, AccountKind::Gmail, "me@gmail.com");
    eng_cfg.backoff_base = Duration::from_millis(40);
    let engine = Arc::new(SyncEngine::new(
        eng_cfg,
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        observer,
    ));
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let key = thread_row_key(acct_id, "9201");

    // 1. Simulate transient connection drop on first replay -> live backoff retries & succeeds!
    server
        .queue_store_or_move_faults(vec![MockFault::DropConnection])
        .await;
    store
        .record_action(
            &key,
            &ThreadAction::Star { on: true },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();

    let handle = Arc::clone(&engine).spawn_live();
    handle.trigger_replay();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if store.pending_status().unwrap().count == 0
            && server
                .message_snapshot("[Gmail]/All Mail", uid1)
                .await
                .unwrap()
                .flags
                .contains(&"\\Flagged".to_string())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for backoff retry to replay Star; pending={:?}, cmds={:?}, msg={:?}",
            store.pending_status().unwrap(),
            server.recorded_commands().await,
            server.message_snapshot("[Gmail]/All Mail", uid1).await
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2. Simulate MAX_REJECTIONS permanent NO responses -> visible rollback!
    let faults = (0..MAX_REJECTIONS)
        .map(|i| MockFault::Reject(format!("permission denied #{i}")))
        .collect();
    server.queue_store_or_move_faults(faults).await;

    store
        .record_action(&key, &ThreadAction::Done, base_ms, DELETE_HOLD_MS)
        .unwrap();
    assert!(store.unified_inbox(10).unwrap().is_empty());
    handle.trigger_replay();

    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !rollbacks.lock().unwrap().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline2,
            "timed out waiting for permanent rejection rollback"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let notices = rollbacks.lock().unwrap().clone();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].subject, "Important Invoice");
    // Local SQLite state rolled back: thread is back in Unified Inbox!
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
    assert_eq!(
        store.pending_status().unwrap(),
        PendingStatus {
            count: 0,
            waiting: 0
        }
    );

    handle.stop().await;
}

#[tokio::test]
async fn gmail_label_apply_remove_create_and_undo_syncs_to_mock_imap() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let uid1 = server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada <ada@example.com>",
                "me@gmail.com",
                "Label Test",
                "<lbl-1@example.com>",
                "Body",
            ),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9301),
            base_ms,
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

    let key = thread_row_key(acct_id, "9301");

    // Create & apply two labels ("Receipts" and "Work/Urgent") -> creates mailboxes and applies X-GM-LABELS.
    let add_rec = store
        .record_action(
            &key,
            &ThreadAction::Label {
                label: "Receipts".to_string(),
                on: true,
            },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();
    let add_urg = store
        .record_action(
            &key,
            &ThreadAction::Label {
                label: "Work/Urgent".to_string(),
                on: true,
            },
            base_ms + 10,
            DELETE_HOLD_MS,
        )
        .unwrap();

    let out = engine.replay_at(base_ms + 100).await.unwrap();
    assert_eq!(out.applied, 2);

    let cmds = server.recorded_commands().await;
    assert!(
        cmds.iter()
            .any(|c| c.contains("CREATE") && c.contains("Receipts")),
        "expected CREATE for new Gmail label Receipts, cmds={cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| c.contains("CREATE") && c.contains("Work/Urgent")),
        "expected CREATE for new Gmail label Work/Urgent, cmds={cmds:?}"
    );
    let snap = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(snap.labels.contains(&"Receipts".to_string()));
    assert!(snap.labels.contains(&"Work/Urgent".to_string()));

    // Remove "Receipts" -> -X-GM-LABELS while preserving "Work/Urgent".
    let rem_rec = store
        .record_action(
            &key,
            &ThreadAction::Label {
                label: "Receipts".to_string(),
                on: false,
            },
            base_ms + 200,
            DELETE_HOLD_MS,
        )
        .unwrap();
    engine.replay_at(base_ms + 300).await.unwrap();
    let snap2 = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(!snap2.labels.contains(&"Receipts".to_string()));
    assert!(snap2.labels.contains(&"Work/Urgent".to_string()));

    // Undo removal of "Receipts", then undo addition of "Work/Urgent".
    store.undo_changes(&[rem_rec.changes[0].id]).unwrap();
    engine.replay_at(base_ms + 400).await.unwrap();
    let snap3 = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(snap3.labels.contains(&"Receipts".to_string()));
    assert!(snap3.labels.contains(&"Work/Urgent".to_string()));

    store
        .undo_changes(&[add_urg.changes[0].id, add_rec.changes[0].id])
        .unwrap();
    engine.replay_at(base_ms + 500).await.unwrap();
    let snap4 = server
        .message_snapshot("[Gmail]/All Mail", uid1)
        .await
        .unwrap();
    assert!(!snap4.labels.contains(&"Receipts".to_string()));
    assert!(!snap4.labels.contains(&"Work/Urgent".to_string()));
    assert!(snap4.labels.contains(&"\\Inbox".to_string()));
}

#[tokio::test]
async fn icloud_folder_label_move_create_replace_and_undo_syncs_to_mock_imap() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let base_ms = now_ms() - 60_000;

    let uid1 = server
        .deliver_message(
            "INBOX",
            sample_rfc5322(
                "Bob <bob@example.com>",
                "me@icloud.com",
                "Folder Label Sync",
                "<ic-lbl-1@icloud.com>",
                "Label me",
            ),
            vec![],
            vec![],
            None,
            base_ms,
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
        auth: ImapAuth::Password("secret".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Imap, "me@icloud.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();

    let rows = store.unified_inbox(10).unwrap();
    let key = rows[0].key.clone();
    let thr_key = rows[0].thread_key.clone();

    // Create & apply "Receipts" -> creates IMAP folder and moves from INBOX to "Receipts".
    let mv1 = store
        .record_action(
            &key,
            &ThreadAction::Label {
                label: "Receipts".to_string(),
                on: true,
            },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();
    engine.replay_at(base_ms + 100).await.unwrap();
    assert!(server.message_snapshot("INBOX", uid1).await.is_none());
    assert_eq!(server.mailbox_uids("Receipts").await.len(), 1);
    assert_eq!(
        store
            .thread_row(acct_id, &thr_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Receipts".to_string()]
    );

    // Replace with newly created "Travel" -> moves from "Receipts" to "Travel".
    let mv2 = store
        .record_action(
            &key,
            &ThreadAction::Label {
                label: "Travel".to_string(),
                on: true,
            },
            base_ms + 200,
            DELETE_HOLD_MS,
        )
        .unwrap();
    engine.replay_at(base_ms + 300).await.unwrap();
    assert!(server.mailbox_uids("Receipts").await.is_empty());
    assert_eq!(server.mailbox_uids("Travel").await.len(), 1);

    // Syncing again preserves the folder-labeled thread in SQLite with single label "Travel".
    engine.sync_once().await.unwrap();
    let row_synced = store.thread_row(acct_id, &thr_key).unwrap().unwrap();
    assert_eq!(row_synced.tags.labels, vec!["Travel".to_string()]);

    // Undo "Travel" -> moves back to "Receipts"; undo "Receipts" -> moves back to INBOX.
    store.undo_changes(&[mv2.changes[0].id]).unwrap();
    engine.replay_at(base_ms + 400).await.unwrap();
    assert!(server.mailbox_uids("Travel").await.is_empty());
    assert_eq!(server.mailbox_uids("Receipts").await.len(), 1);
    assert_eq!(
        store
            .thread_row(acct_id, &thr_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Receipts".to_string()]
    );

    store.undo_changes(&[mv1.changes[0].id]).unwrap();
    engine.replay_at(base_ms + 500).await.unwrap();
    assert!(server.mailbox_uids("Receipts").await.is_empty());
    assert_eq!(server.mailbox_uids("INBOX").await.len(), 1);
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
}
