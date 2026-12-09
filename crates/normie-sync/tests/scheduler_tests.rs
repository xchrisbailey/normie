use normie_core::domain::{Address, OutboxState, OutgoingMessage};
use normie_core::store::Store;
use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
use normie_sync::scheduler::{
    MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent,
};
use normie_sync::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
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
