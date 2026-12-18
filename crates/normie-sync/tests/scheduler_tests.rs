use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::{
    AccountKind, Address, OutboxState, OutgoingMessage, SNOOZED_LABEL, ThreadAction, thread_row_key,
};
use normie_core::store::{DELETE_HOLD_MS, Store};
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::mock_imap::MockImapServer;
use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
use normie_sync::scheduler::{
    MapSmtpRouter, ScheduledJobKind, Scheduler, SchedulerConfig, SchedulerEvent,
};
use normie_sync::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncObserver};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "normie-sched-test-{name}-{}-{id}.sqlite",
            std::process::id()
        )))
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let s = self.0.to_string_lossy();
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{s}-wal"));
        let _ = std::fs::remove_file(format!("{s}-shm"));
    }
}

fn test_message(subject: &str) -> OutgoingMessage {
    OutgoingMessage {
        account_id: "gmail:me@example.com".to_string(),
        from: Address {
            name: Some("Me".to_string()),
            address: "me@example.com".to_string(),
        },
        to: vec![Address {
            name: Some("Alice".to_string()),
            address: "alice@example.com".to_string(),
        }],
        cc: Vec::new(),
        bcc: vec![Address {
            name: None,
            address: "hidden@example.com".to_string(),
        }],
        subject: subject.to_string(),
        body: "Hi **Alice**".to_string(),
        in_reply_to: None,
        references: None,
        attachments: Vec::new(),
        remind_at: None,
    }
}

#[tokio::test]
async fn scheduler_delivers_after_hold_window_and_supports_cancel_before_send() {
    let db = TempDb::new("deliver_cancel");
    let store = Store::open(&db.0).unwrap();
    let server = MockSmtpServer::start(MockSmtpConfig {
        auth: MockSmtpAuthMode::None,
    })
    .await
    .unwrap();

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        "gmail:me@example.com",
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: server.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: Duration::from_secs(5),
        })),
    );

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = Arc::new(
        Scheduler::new(
            store.clone(),
            router,
            SchedulerConfig {
                max_attempts: 3,
                retry_backoff: Duration::from_millis(50),
            },
        )
        .with_event_callback(Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        })),
    );
    let handle = scheduler.spawn();

    let t0 = now_ms();
    let msg_cancel = test_message("Should cancel");
    let cancel_id = store
        .enqueue_outbox(&msg_cancel, "<cancel@example.com>", t0 + 150, t0)
        .unwrap();
    handle.notify();

    // Cancel within the hold window
    let cancelled = store.cancel_outbox_item(cancel_id).unwrap();
    assert_eq!(cancelled.as_ref(), Some(&msg_cancel));
    handle.notify();

    // Enqueue a real message with a 100ms hold window
    let t1 = now_ms();
    let msg_send = test_message("Should deliver");
    let send_id = store
        .enqueue_outbox(&msg_send, "<send@example.com>", t1 + 100, t1)
        .unwrap();
    handle.notify();

    // Wait for delivery event
    let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .expect("timed out waiting for outbox delivery")
        .expect("event channel closed");
    assert_eq!(
        ev,
        SchedulerEvent::OutboxSent {
            id: send_id,
            account_id: "gmail:me@example.com".to_string(),
            message_id: "<send@example.com>".to_string(),
        }
    );

    // Wait past the cancelled item's original send_at to verify it was NOT sent
    tokio::time::sleep(Duration::from_millis(120)).await;
    let st = server.state().lock().await;
    assert_eq!(st.received.len(), 1);
    assert_eq!(
        st.received[0].rcpt_to,
        vec!["alice@example.com", "hidden@example.com"]
    );
    let wire = String::from_utf8_lossy(&st.received[0].raw_data);
    assert!(wire.contains("Subject: Should deliver"));
    assert!(!wire.to_ascii_lowercase().contains("bcc:"));
    assert!(store.list_outbox().unwrap().is_empty());

    handle.stop().await;
    store.close().unwrap();
}

#[tokio::test]
async fn scheduler_retries_transient_4xx_and_fails_permanent_5xx() {
    let db = TempDb::new("retry_fail");
    let store = Store::open(&db.0).unwrap();
    let server = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        "gmail:me@example.com",
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: server.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: Duration::from_secs(5),
        })),
    );

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = Arc::new(
        Scheduler::new(
            store.clone(),
            router,
            SchedulerConfig {
                max_attempts: 3,
                retry_backoff: Duration::from_millis(40),
            },
        )
        .with_event_callback(Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        })),
    );
    let handle = scheduler.spawn();

    // 451 transient error -> retries and succeeds
    {
        let mut st = server.state().lock().await;
        st.next_data_error = Some((451, "4.3.0 Temporary failure".to_string()));
    }
    let t0 = now_ms();
    let retry_id = store
        .enqueue_outbox(&test_message("Retry me"), "<retry@example.com>", t0, t0)
        .unwrap();
    handle.notify();

    let ev1 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev1, SchedulerEvent::OutboxRetrying { id, .. } if id == retry_id));

    let ev2 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev2, SchedulerEvent::OutboxSent { id, .. } if id == retry_id));

    // 550 permanent error -> transitions to Failed immediately
    {
        let mut st = server.state().lock().await;
        st.next_rcpt_error = Some((550, "5.1.1 Mailbox unavailable".to_string()));
    }
    let t1 = now_ms();
    let perm_id = store
        .enqueue_outbox(&test_message("Bounce me"), "<perm@example.com>", t1, t1)
        .unwrap();
    handle.notify();

    let ev3 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev3,
        SchedulerEvent::OutboxFailed {
            id,
            permanent: true,
            ..
        } if id == perm_id
    ));
    let items = store.list_outbox().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].state, OutboxState::Failed);

    handle.stop().await;
    store.close().unwrap();
}

fn sample_rfc5322(from: &str, to: &str, subject: &str, msg_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: {msg_id}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

#[tokio::test]
async fn scheduler_picks_earliest_due_across_outbox_snooze_and_reminder() {
    let db = TempDb::new("earliest");
    let store = Store::open(&db.0).unwrap();
    let router = Arc::new(MapSmtpRouter::new());
    let scheduler = Scheduler::new(store.clone(), router, SchedulerConfig::default());

    let t0 = now_ms();
    assert_eq!(scheduler.next_due_at_ms().unwrap(), None);

    // Reminder at t0 + 30_000
    store
        .add_reminder("gmail:me@example.com", "<m1@example.com>", t0 + 30_000)
        .unwrap();
    assert_eq!(
        scheduler.next_due_at_ms().unwrap(),
        Some((ScheduledJobKind::Reminder, t0 + 30_000))
    );

    // Outbox at t0 + 20_000 (earlier)
    store
        .enqueue_outbox(&test_message("Later"), "<m2@example.com>", t0 + 20_000, t0)
        .unwrap();
    assert_eq!(
        scheduler.next_due_at_ms().unwrap(),
        Some((ScheduledJobKind::Outbox, t0 + 20_000))
    );

    // Snooze at t0 + 10_000 (earliest)
    let snooze_at = t0 + 10_000;
    store
        .with_writer(move |conn| {
            conn.execute(
                "INSERT INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                 VALUES ('gmail:me@example.com', 'thr-1', ?1, '[]')",
                [snooze_at],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        scheduler.next_due_at_ms().unwrap(),
        Some((ScheduledJobKind::Snooze, t0 + 10_000))
    );

    store.close().unwrap();
}

#[tokio::test]
async fn snooze_hides_and_wakes_thread_locally_and_on_mock_imap_servers() {
    // 1. Gmail: removes \Inbox, adds Snoozed label; on wake restores \Inbox and removes Snoozed.
    let gmail_server = MockImapServer::start_gmail().await.unwrap();
    let base_ms = now_ms() - 30_000;
    let gm_uid = gmail_server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Ada <ada@example.com>",
                "me@gmail.com",
                "Snooze Gmail",
                "<gm-s1@example.com>",
                "Snooze me",
            ),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9201),
            base_ms,
        )
        .await;

    // 2. iCloud folder server: moves INBOX -> Snoozed; on wake moves Snoozed -> INBOX.
    let icloud_server = MockImapServer::start_icloud().await.unwrap();
    let _ic_uid = icloud_server
        .deliver_message(
            "INBOX",
            sample_rfc5322(
                "Bob <bob@example.com>",
                "me@icloud.com",
                "Snooze iCloud",
                "<ic-s1@icloud.com>",
                "Snooze folder",
            ),
            vec![],
            vec![],
            None,
            base_ms + 1_000,
        )
        .await;

    let db = TempDb::new("snooze_imap");
    let store = Store::open(&db.0).unwrap();

    let gm_acct = "gmail:me@gmail.com";
    let gm_engine = Arc::new(SyncEngine::new(
        SyncEngineConfig::new(gm_acct, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: gmail_server.port(),
            security: ImapSecurity::Plaintext,
            user: "me@gmail.com".to_string(),
            auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
            saves_sent: true,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    ));
    gm_engine.start().await.unwrap();
    gm_engine.sync_once().await.unwrap();

    let ic_acct = "imap:me@icloud.com";
    let ic_engine = Arc::new(SyncEngine::new(
        SyncEngineConfig::new(ic_acct, AccountKind::Imap, "me@icloud.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: icloud_server.port(),
            security: ImapSecurity::Plaintext,
            user: "me@icloud.com".to_string(),
            auth: ImapAuth::Password("secret".to_string()),
            saves_sent: false,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    ));
    ic_engine.start().await.unwrap();
    ic_engine.sync_once().await.unwrap();

    let gm_key = thread_row_key(gm_acct, "9201");
    let ic_row = store
        .unified_inbox(10)
        .unwrap()
        .into_iter()
        .find(|r| r.account_id == ic_acct)
        .unwrap();
    let ic_key = ic_row.key.clone();

    let wake_at = now_ms() + 120;
    store
        .record_action(
            &gm_key,
            &ThreadAction::Snooze { until: wake_at },
            now_ms(),
            DELETE_HOLD_MS,
        )
        .unwrap();
    store
        .record_action(
            &ic_key,
            &ThreadAction::Snooze {
                until: wake_at + 20,
            },
            now_ms(),
            DELETE_HOLD_MS,
        )
        .unwrap();

    // Both hidden from non-Snoozed inbox immediately
    let rows_while_snoozed = store.unified_inbox(10).unwrap();
    assert!(
        rows_while_snoozed
            .iter()
            .all(|r| r.tags.snoozed_until.is_some())
    );

    // Replay snoozes to both IMAP servers
    gm_engine.replay().await.unwrap();
    ic_engine.replay().await.unwrap();

    let gm_remote_snoozed = gmail_server
        .message_snapshot("[Gmail]/All Mail", gm_uid)
        .await
        .unwrap();
    assert!(!gm_remote_snoozed.labels.contains(&"\\Inbox".to_string()));
    assert!(
        gm_remote_snoozed
            .labels
            .contains(&SNOOZED_LABEL.to_string())
    );
    assert!(icloud_server.mailbox_messages("INBOX").await.is_empty());
    assert_eq!(icloud_server.mailbox_messages(SNOOZED_LABEL).await.len(), 1);

    // Start unified Scheduler with replay callback wired to both engines
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let gm_replay = Arc::clone(&gm_engine);
    let ic_replay = Arc::clone(&ic_engine);
    let (replay_tx, mut replay_rx) = mpsc::unbounded_channel::<String>();
    let scheduler = Arc::new(
        Scheduler::new(
            store.clone(),
            Arc::new(MapSmtpRouter::new()),
            SchedulerConfig::default(),
        )
        .with_replay_callback(Arc::new(move |acct| {
            let _ = replay_tx.send(acct.to_string());
        }))
        .with_event_callback(Arc::new(move |ev| {
            let _ = ev_tx.send(ev);
        })),
    );
    let handle = scheduler.spawn();
    handle.notify();

    let mut woke_events = Vec::new();
    for _ in 0..2 {
        let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("timed out waiting for SnoozeWoke")
            .unwrap();
        woke_events.push(ev);
    }
    assert!(woke_events.iter().any(
        |e| matches!(e, SchedulerEvent::SnoozeWoke { account_id, .. } if account_id == gm_acct)
    ));
    assert!(woke_events.iter().any(
        |e| matches!(e, SchedulerEvent::SnoozeWoke { account_id, .. } if account_id == ic_acct)
    ));

    // Drain replay triggers and run replay on both engines
    while let Ok(acct) = replay_rx.try_recv() {
        if acct == gm_acct {
            gm_replay.replay().await.unwrap();
        } else if acct == ic_acct {
            ic_replay.replay().await.unwrap();
        }
    }

    // Both threads are back in Inbox locally and on both mock IMAP servers
    let inbox_after = store.unified_inbox(10).unwrap();
    assert_eq!(inbox_after.len(), 2);
    assert!(inbox_after.iter().all(|r| r.tags.snoozed_until.is_none()));

    let gm_remote_woken = gmail_server
        .message_snapshot("[Gmail]/All Mail", gm_uid)
        .await
        .unwrap();
    assert!(gm_remote_woken.labels.contains(&"\\Inbox".to_string()));
    assert!(!gm_remote_woken.labels.contains(&SNOOZED_LABEL.to_string()));
    assert_eq!(icloud_server.mailbox_messages("INBOX").await.len(), 1);
    assert!(
        icloud_server
            .mailbox_messages(SNOOZED_LABEL)
            .await
            .is_empty()
    );

    handle.stop().await;
    store.close().unwrap();
}

#[tokio::test]
async fn reminder_resurfaces_via_scheduler_and_auto_cancels_when_imap_reply_arrives() {
    let imap_server = MockImapServer::start_gmail().await.unwrap();
    let smtp_server = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();
    let db = TempDb::new("reminder_sched");
    let store = Store::open(&db.0).unwrap();

    let acct = "gmail:me@gmail.com";
    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: imap_server.port(),
            security: ImapSecurity::Plaintext,
            user: "me@gmail.com".to_string(),
            auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
            saves_sent: true,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        acct,
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: smtp_server.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: Duration::from_secs(5),
        })),
    );

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = Arc::new(
        Scheduler::new(store.clone(), router, SchedulerConfig::default()).with_event_callback(
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        ),
    );
    let handle = scheduler.spawn();

    // 1. Send message with Reminder due in 180ms; no reply arrives -> resurfaces!
    let t0 = now_ms();
    let rem_msg_id = "<rem-1@gmail.com>";
    let mut msg1 = test_message("Check in");
    msg1.account_id = acct.to_string();
    msg1.from.address = "me@gmail.com".to_string();
    msg1.remind_at = Some(t0 + 180);
    store.enqueue_outbox(&msg1, rem_msg_id, t0, t0).unwrap();
    handle.notify();

    // Wait for SMTP send
    let sent_ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(sent_ev, SchedulerEvent::OutboxSent { .. }));

    // Deliver sent message to server's Sent / All Mail and sync into SQLite
    imap_server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Me <me@gmail.com>",
                "alice@example.com",
                "Check in",
                rem_msg_id,
                "Did you see this?",
            ),
            vec!["\\Seen".to_string()],
            vec!["\\Sent".to_string()],
            Some(9301),
            t0 + 10,
        )
        .await;
    engine.sync_once().await.unwrap();
    assert!(store.unified_inbox(10).unwrap().is_empty());

    // Scheduler wakes at due_at and resurfaces thread
    let rem_ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rem_ev,
        SchedulerEvent::ReminderFired {
            account_id: acct.to_string(),
            thread_key: "9301".to_string(),
        }
    );
    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].tags.reminder);

    // 2. Second message with Reminder: inbound reply arrives on MockImapServer before due time -> auto-cancels!
    let t1 = now_ms();
    let rem_msg_id2 = "<rem-2@gmail.com>";
    let mut msg2 = test_message("Reply expected");
    msg2.account_id = acct.to_string();
    msg2.from.address = "me@gmail.com".to_string();
    msg2.remind_at = Some(t1 + 400);
    store.enqueue_outbox(&msg2, rem_msg_id2, t1, t1).unwrap();
    handle.notify();

    let sent_ev2 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(sent_ev2, SchedulerEvent::OutboxSent { .. }));

    imap_server
        .deliver_message(
            "[Gmail]/All Mail",
            sample_rfc5322(
                "Me <me@gmail.com>",
                "alice@example.com",
                "Reply expected",
                rem_msg_id2,
                "Please reply",
            ),
            vec!["\\Seen".to_string()],
            vec!["\\Sent".to_string()],
            Some(9302),
            t1 + 10,
        )
        .await;
    imap_server
        .deliver_message(
            "[Gmail]/All Mail",
            b"From: Alice <alice@example.com>\r\nTo: me@gmail.com\r\nSubject: Re: Reply expected\r\nDate: Tue, 08 Dec 2026 12:05:00 +0000\r\nMessage-ID: <alice-reply@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGot it!\r\n".to_vec(),
            vec![],
            vec!["\\Inbox".to_string()],
            Some(9302),
            t1 + 30,
        )
        .await;
    engine.sync_once().await.unwrap();

    // Auto-cancelled immediately on sync; wait past due time to confirm ReminderFired never emits
    assert_eq!(store.next_reminder_due_at().unwrap(), None);
    let extra = tokio::time::timeout(Duration::from_millis(450), ev_rx.recv()).await;
    assert!(extra.is_err(), "expected no ReminderFired after reply");

    handle.stop().await;
    store.close().unwrap();
}

#[tokio::test]
async fn send_later_persists_across_store_restart_and_delivers_via_smtp() {
    let db = TempDb::new("send_later_restart");
    let server = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();

    let t0 = now_ms();
    let send_at = t0 + 800;
    let scheduled_id = {
        let store = Store::open(&db.0).unwrap();
        let id = store
            .enqueue_outbox(
                &test_message("Send Later Subject"),
                "<later@example.com>",
                send_at,
                t0,
            )
            .unwrap();
        store.close().unwrap();
        id
    };

    // Reopen Store (simulated app restart) and attach Scheduler
    let reopened = Store::open(&db.0).unwrap();
    let list = reopened.list_outbox().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, scheduled_id);
    assert_eq!(list[0].send_at, send_at);

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        "gmail:me@example.com",
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: server.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: Duration::from_secs(5),
        })),
    );

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = Arc::new(
        Scheduler::new(reopened.clone(), router, SchedulerConfig::default()).with_event_callback(
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        ),
    );
    let handle = scheduler.spawn();

    // Must not deliver before send_at
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(server.state().lock().await.received.is_empty());

    // Delivers at send_at
    let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .expect("timed out waiting for scheduled Send Later delivery")
        .unwrap();
    assert_eq!(
        ev,
        SchedulerEvent::OutboxSent {
            id: scheduled_id,
            account_id: "gmail:me@example.com".to_string(),
            message_id: "<later@example.com>".to_string(),
        }
    );
    assert!(reopened.list_outbox().unwrap().is_empty());
    let st = server.state().lock().await;
    assert_eq!(st.received.len(), 1);
    let wire = String::from_utf8_lossy(&st.received[0].raw_data);
    assert!(wire.contains("Subject: Send Later Subject"));

    handle.stop().await;
    reopened.close().unwrap();
}

#[tokio::test]
async fn outbox_appends_to_sent_when_saves_sent_is_false_and_skips_when_true() {
    use normie_core::credentials::{CredentialStore, InMemoryCredentialStore};
    use normie_sync::accounts::AccountManager;
    use normie_sync::scheduler::SentAppender;

    let db = TempDb::new("sent_append");
    let env_dir = db.0.parent().unwrap().to_path_buf();
    let store = Store::open(&db.0).unwrap();
    let gmail_imap = MockImapServer::start_gmail().await.unwrap();
    let icloud_imap = MockImapServer::start_icloud().await.unwrap();
    let smtp = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();

    let gm_acct = "gmail:me@gmail.com";
    let gm_engine = Arc::new(SyncEngine::new(
        SyncEngineConfig::new(gm_acct, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: gmail_imap.port(),
            security: ImapSecurity::Plaintext,
            user: "me@gmail.com".to_string(),
            auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
            saves_sent: true,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    ));
    gm_engine.start().await.unwrap();

    let ic_acct = "imap:me@icloud.com";
    let ic_engine = Arc::new(SyncEngine::new(
        SyncEngineConfig::new(ic_acct, AccountKind::Imap, "me@icloud.com"),
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: icloud_imap.port(),
            security: ImapSecurity::Plaintext,
            user: "me@icloud.com".to_string(),
            auth: ImapAuth::Password("secret".to_string()),
            saves_sent: false,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    ));
    ic_engine.start().await.unwrap();

    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&env_dir, cred_store, store.clone()).unwrap();
    mgr.register_sync_engine(gm_acct, Arc::clone(&gm_engine));
    mgr.register_sync_engine(ic_acct, Arc::clone(&ic_engine));

    let router = Arc::new(MapSmtpRouter::new());
    let transport = Arc::new(MailSendTransport::new(SmtpConfig {
        host: "127.0.0.1".to_string(),
        port: smtp.port(),
        security: SmtpSecurity::Plaintext,
        auth: SmtpAuth::None,
        tls_config: None,
        timeout: Duration::from_secs(5),
    }));
    router.insert(
        gm_acct,
        Arc::clone(&transport) as Arc<dyn normie_sync::smtp::SmtpSender>,
    );
    router.insert(ic_acct, transport);

    let scheduler = Scheduler::new(
        store.clone(),
        Arc::clone(&router) as Arc<dyn normie_sync::scheduler::AccountSmtpRouter>,
        SchedulerConfig::default(),
    )
    .with_sent_appender(Arc::new(mgr));

    let t0 = now_ms();
    let mut gm_msg = test_message("Gmail Outbound");
    gm_msg.account_id = gm_acct.to_string();
    gm_msg.from.address = "me@gmail.com".to_string();
    store
        .enqueue_outbox(&gm_msg, "<gm-sent@example.com>", t0, t0)
        .unwrap();

    let mut ic_msg = test_message("iCloud Outbound");
    ic_msg.account_id = ic_acct.to_string();
    ic_msg.from.address = "me@icloud.com".to_string();
    store
        .enqueue_outbox(&ic_msg, "<ic-sent@example.com>", t0, t0)
        .unwrap();

    let (sent, had_retry) = scheduler.run_due_outbox(t0).await.unwrap();
    assert_eq!(sent, 2);
    assert!(!had_retry);
    assert!(store.list_outbox().unwrap().is_empty());

    // saves_sent = false -> appended with \Seen to Sent Messages
    let ic_sent = icloud_imap.mailbox_messages("Sent Messages").await;
    assert_eq!(ic_sent.len(), 1);
    assert!(ic_sent[0].flags.contains(&"\\Seen".to_string()));
    let ic_raw = String::from_utf8_lossy(&ic_sent[0].raw);
    assert!(ic_raw.contains("Subject: iCloud Outbound"));

    // saves_sent = true -> skipped APPEND
    assert!(
        gmail_imap
            .mailbox_messages("[Gmail]/Sent Mail")
            .await
            .is_empty()
    );

    // Filing failure must NOT retry SMTP or unmark sent
    struct FailingAppender;
    #[async_trait::async_trait]
    impl SentAppender for FailingAppender {
        async fn append_sent(&self, _account_id: &str, _raw: &[u8]) -> Result<(), String> {
            Err("simulated APPEND error".to_string())
        }
    }

    let fail_scheduler = Scheduler::new(store.clone(), router, SchedulerConfig::default())
        .with_sent_appender(Arc::new(FailingAppender));
    store
        .enqueue_outbox(&ic_msg, "<ic-fail-append@example.com>", t0, t0)
        .unwrap();
    let (sent2, had_retry2) = fail_scheduler.run_due_outbox(t0).await.unwrap();
    assert_eq!(sent2, 1);
    assert!(!had_retry2);
    assert!(store.list_outbox().unwrap().is_empty());
    assert_eq!(smtp.state().lock().await.received.len(), 3);
}

#[tokio::test]
async fn send_later_dispatches_promptly_when_already_due_on_open() {
    let db = TempDb::new("send_later_due_on_open");
    let server = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();

    // Enqueue a Send Later item whose scheduled send_at has already passed while the app was closed.
    let now = now_ms();
    let created_at = now - 3_600_000;
    let past_due_at = now - 60_000;
    let scheduled_id = {
        let store = Store::open(&db.0).unwrap();
        let id = store
            .enqueue_outbox(
                &test_message("Due On Open Subject"),
                "<due-on-open@example.com>",
                past_due_at,
                created_at,
            )
            .unwrap();
        store.close().unwrap();
        id
    };

    // Reopen Store (simulating Normie opening) and spawn Scheduler.
    let reopened = Store::open(&db.0).unwrap();
    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        "gmail:me@example.com",
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: server.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: Duration::from_secs(5),
        })),
    );

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let scheduler = Arc::new(
        Scheduler::new(reopened.clone(), router, SchedulerConfig::default()).with_event_callback(
            Arc::new(move |ev| {
                let _ = ev_tx.send(ev);
            }),
        ),
    );
    let handle = scheduler.spawn();

    // Dispatches immediately on open without waiting for any long timer.
    let ev = tokio::time::timeout(Duration::from_millis(800), ev_rx.recv())
        .await
        .expect("timed out waiting for due-on-open Send Later dispatch")
        .unwrap();
    assert_eq!(
        ev,
        SchedulerEvent::OutboxSent {
            id: scheduled_id,
            account_id: "gmail:me@example.com".to_string(),
            message_id: "<due-on-open@example.com>".to_string(),
        }
    );
    assert!(reopened.list_outbox().unwrap().is_empty());
    let st = server.state().lock().await;
    assert_eq!(st.received.len(), 1);
    let wire = String::from_utf8_lossy(&st.received[0].raw_data);
    assert!(wire.contains("Subject: Due On Open Subject"));

    handle.stop().await;
    reopened.close().unwrap();
}
