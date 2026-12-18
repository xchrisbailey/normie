use normie_app::shell::{
    MAX_IOS_SCHEDULED_NOTIFICATIONS, RecordingBadgeSink, RecordingNotificationSink,
    RecordingScheduledNotificationSink, ScheduledNotificationKind,
};
use normie_core::credentials::{
    CredentialStore, CredentialStoreError, InMemoryCredentialStore, StoredCredential,
    account_service_name,
};
use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::{
    AccountKind, Address, OutgoingMessage, ThreadAction, generate_message_id,
};
use normie_core::safe_storage::{
    AccountRecord, AccountSecretPayload, ElectronAccountStatus, accounts_file_path,
    read_accounts_file, write_accounts_file,
};
use normie_core::splits::{SplitEntry, StringOrList, save_splits_atomic};
use normie_core::store::Store;
use normie_ios::{
    BackgroundRefreshConfig, IosBootstrapConfig, bootstrap_app_with_controller,
    queue_cold_notification_tap, run_background_refresh,
};
use normie_sync::accounts::{
    AccountManager, PasswordAccountSettings, PasswordProvider, SecurityMode, ServerEndpoint,
};
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
use normie_sync::oauth::GoogleClientConfig;
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncObserver};
use rune::Env;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rfc5322(from: &str, to: &str, subject: &str, date_ms: i64, msg_id: &str, body: &str) -> Vec<u8> {
    let date_hdr = chrono::DateTime::from_timestamp_millis(date_ms)
        .unwrap()
        .to_rfc2822();
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {date_hdr}\r\nMessage-ID: {msg_id}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

fn imap_account_record(
    id: &str,
    email: &str,
    imap_port: u16,
    smtp_port: u16,
    cred_store: &dyn CredentialStore,
) -> AccountRecord {
    let settings = PasswordAccountSettings {
        provider: PasswordProvider::Imap,
        email: email.to_string(),
        user: email.to_string(),
        imap: ServerEndpoint {
            host: "127.0.0.1".to_string(),
            port: imap_port,
            security: SecurityMode::None,
        },
        smtp: ServerEndpoint {
            host: "127.0.0.1".to_string(),
            port: smtp_port,
            security: SecurityMode::None,
        },
        saves_sent: true,
    };
    let secret = serde_json::to_vec(&AccountSecretPayload::Password {
        password: "pw".to_string(),
    })
    .unwrap();
    cred_store
        .write(&account_service_name(id), id, &secret)
        .unwrap();
    AccountRecord {
        id: id.to_string(),
        kind: AccountKind::Imap,
        email: email.to_string(),
        status: ElectronAccountStatus::Ok,
        identities: None,
        settings: Some(serde_json::to_value(settings).unwrap()),
    }
}

#[test]
fn headless_background_refresh_replays_triage_syncs_inbox_headers_runs_due_jobs_and_notifies_with_badge()
 {
    let rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());
    let mut imap_state = MockImapState::generic_imap();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("pw".to_string());
    let imap = rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();
    let smtp = rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::PlainOrLogin {
                user: "ada@example.com".to_string(),
                password: "pw".to_string(),
            },
        }))
        .unwrap();

    let tmp = TempDir::new("normie-bg-headless");
    let db_path = tmp.dir.join("normie.sqlite");
    let store = Store::open(&db_path).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let acct_id = "imap:ada@example.com@127.0.0.1";
    let rec = imap_account_record(
        acct_id,
        "ada@example.com",
        imap.port(),
        smtp.port(),
        cred_store.as_ref(),
    );
    write_accounts_file(&accounts_file_path(&tmp.dir), std::slice::from_ref(&rec)).unwrap();
    store
        .upsert_account(acct_id, AccountKind::Imap, "ada@example.com")
        .unwrap();

    // Configure Splits: notifying Split for alerts@example.com, silent Inbox.
    save_splits_atomic(
        &tmp.dir.join("splits.json"),
        &[
            SplitEntry {
                id: "inbox".to_string(),
                name: None,
                notify: Some(false),
                from: None,
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            },
            SplitEntry {
                id: "alerts".to_string(),
                name: Some("Alerts".to_string()),
                notify: Some(true),
                from: Some(StringOrList::One("alerts@example.com".to_string())),
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            },
        ],
    )
    .unwrap();

    let t0 = now_ms();
    // Deliver 2 initial messages: one for Done replay, one to snooze, plus one for Reminder.
    let raw_done = rfc5322(
        "Grace <grace@example.com>",
        "ada@example.com",
        "Initial To Done",
        t0 - 20_000,
        "<bg-done@example.com>",
        "Done body",
    );
    let raw_snooze = rfc5322(
        "Lin <lin@example.com>",
        "ada@example.com",
        "Snoozed Due",
        t0 - 15_000,
        "<bg-snooze@example.com>",
        "Snooze body",
    );
    let raw_rem = rfc5322(
        "ada@example.com",
        "team@example.com",
        "Reminder Due",
        t0 - 10_000,
        "<bg-rem@example.com>",
        "Reminder body",
    );
    rt.block_on(imap.deliver_message(
        "INBOX",
        raw_done,
        vec!["\\Seen".to_string()],
        vec![],
        None,
        t0 - 20_000,
    ));
    rt.block_on(imap.deliver_message("INBOX", raw_snooze, vec![], vec![], None, t0 - 15_000));
    rt.block_on(imap.deliver_message(
        "INBOX",
        raw_rem,
        vec!["\\Seen".to_string()],
        vec![],
        None,
        t0 - 10_000,
    ));

    // Perform initial baseline sync so CONDSTORE state is established.
    let mgr = AccountManager::new(&tmp.dir, Arc::clone(&cred_store), store.clone()).unwrap();
    let imap_cfg = mgr.imap_config_for_record(&rec, None, None).unwrap();
    let baseline_engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Imap, "ada@example.com"),
        Box::new(normie_sync::imap_provider::ImapProvider::new(imap_cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    rt.block_on(baseline_engine.start()).unwrap();
    rt.block_on(baseline_engine.sync_once()).unwrap();

    let initial_rows = store.unified_inbox(20).unwrap();
    let done_row = initial_rows
        .iter()
        .find(|r| r.subject == "Initial To Done")
        .unwrap();
    let snooze_row = initial_rows
        .iter()
        .find(|r| r.subject == "Snoozed Due")
        .unwrap();

    // Queue a due Snooze and replay it via baseline_engine so UIDPLUS moved_uids is recorded;
    // then queue a pending Done action, a due Reminder, and a due Outbox send.
    store
        .record_action(
            &snooze_row.key,
            &ThreadAction::Snooze { until: t0 - 1_000 },
            t0,
            0,
        )
        .unwrap();
    rt.block_on(baseline_engine.replay()).unwrap();
    rt.block_on(baseline_engine.close());
    store
        .record_action(&done_row.key, &ThreadAction::Done, t0, 0)
        .unwrap();
    store
        .add_reminder(acct_id, "<bg-rem@example.com>", t0 - 500)
        .unwrap();
    store
        .enqueue_outbox(
            &OutgoingMessage {
                account_id: acct_id.to_string(),
                from: Address {
                    name: Some("Ada".to_string()),
                    address: "ada@example.com".to_string(),
                },
                to: vec![Address {
                    name: None,
                    address: "friend@example.com".to_string(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Bg Outbox Hello".to_string(),
                body: "Sent from background refresh".to_string(),
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
                remind_at: None,
            },
            &generate_message_id("ada@example.com", t0, 1),
            t0 - 200,
            t0 - 200,
        )
        .unwrap();

    // Deliver two new messages to INBOX (one matching notifying Split, one non-notifying) and one to Archive.
    let t_arrive = now_ms();
    let raw_alert = rfc5322(
        "Pager <alerts@example.com>",
        "ada@example.com",
        "Prod Alert",
        t_arrive,
        "<bg-alert@example.com>",
        "Wake up!",
    );
    let raw_other = rfc5322(
        "Newsletter <other@example.com>",
        "ada@example.com",
        "Silent Arrival",
        t_arrive,
        "<bg-other@example.com>",
        "Quiet",
    );
    let raw_archive = rfc5322(
        "Old <old@example.com>",
        "ada@example.com",
        "Archive Should Not Sync",
        t_arrive,
        "<bg-arch@example.com>",
        "Archived",
    );
    let uid_alert =
        rt.block_on(imap.deliver_message("INBOX", raw_alert, vec![], vec![], None, t_arrive));
    let uid_other =
        rt.block_on(imap.deliver_message("INBOX", raw_other, vec![], vec![], None, t_arrive));
    rt.block_on(imap.deliver_message("Archive", raw_archive, vec![], vec![], None, t_arrive));
    store.close().unwrap();

    // Run headless background refresh WITHOUT ever calling normie_ios_create_view / bootstrap_app!
    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let badge_sink = Arc::new(RecordingBadgeSink::default());
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let outcome = run_background_refresh(
        BackgroundRefreshConfig::new(tmp.dir.clone())
            .with_credential_store(cred_store)
            .with_sync_runtime(Arc::clone(&rt))
            .with_notification_sink(notify_sink.clone())
            .with_badge_sink(badge_sink.clone())
            .with_now_ms(t_arrive),
        &cancel_rx,
    )
    .unwrap();

    assert!(!outcome.canceled);
    assert_eq!(outcome.accounts_synced, 1);
    assert_eq!(outcome.new_mail, 2);
    assert_eq!(outcome.snoozes_woke, 1);
    assert_eq!(outcome.reminders_fired, 1);
    assert_eq!(outcome.outbox_sent, 1);
    assert_eq!(outcome.notifications_sent, 1);

    // Only the notifying Split thread ("Prod Alert") fired an immediate local notification.
    let posted = notify_sink.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].body, "Prod Alert");
    assert_eq!(posted[0].title, "Pager");

    // Badge matches unread non-snoozed count (Snoozed Due unread + Prod Alert unread + Silent Arrival unread = 3).
    assert_eq!(outcome.badge_count, 3);
    assert_eq!(badge_sink.latest(), Some(3));

    // Verify Outbox was sent via MockSmtpServer and Done was replayed to Archive.
    let sent_msgs = rt.block_on(async { smtp.state().lock().await.received.clone() });
    assert_eq!(sent_msgs.len(), 1);
    assert!(String::from_utf8_lossy(&sent_msgs[0].raw_data).contains("Subject: Bg Outbox Hello"));
    assert!(
        rt.block_on(imap.mailbox_messages("Archive"))
            .iter()
            .any(|m| m.raw
                == rfc5322(
                    "Grace <grace@example.com>",
                    "ada@example.com",
                    "Initial To Done",
                    t0 - 20_000,
                    "<bg-done@example.com>",
                    "Done body",
                ))
    );

    // Verify header-only: bodies for newly arrived UIDs were NOT fetched, and Archive was NOT synced beyond baseline.
    let check_store = Store::open(&db_path).unwrap();
    let needing_bodies = check_store
        .uids_needing_bodies(acct_id, "INBOX", t_arrive - 60_000, 10)
        .unwrap();
    assert!(needing_bodies.contains(&uid_alert));
    assert!(needing_bodies.contains(&uid_other));
    let inbox_after = check_store.unified_inbox(20).unwrap();
    assert!(
        !inbox_after
            .iter()
            .any(|r| r.subject == "Archive Should Not Sync")
    );
    assert!(inbox_after.iter().any(|r| r.subject == "Snoozed Due"));
    assert!(inbox_after.iter().any(|r| r.subject == "Reminder Due"));
}

#[test]
fn background_refresh_cancels_promptly_mid_flight_keeping_partial_progress() {
    let rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());
    let mut state_a = MockImapState::generic_imap();
    state_a.expected_user = Some("a@example.com".to_string());
    state_a.expected_password = Some("pw".to_string());
    let imap_a = rt
        .block_on(MockImapServer::start_with_state(state_a))
        .unwrap();

    let mut state_b = MockImapState::generic_imap();
    state_b.expected_user = Some("b@example.com".to_string());
    state_b.expected_password = Some("pw".to_string());
    let imap_b = rt
        .block_on(MockImapServer::start_with_state(state_b))
        .unwrap();

    let tmp = TempDir::new("normie-bg-cancel");
    let db_path = tmp.dir.join("normie.sqlite");
    let store = Store::open(&db_path).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let id_a = "imap:a@example.com@127.0.0.1";
    let id_b = "imap:b@example.com@127.0.0.1";
    let rec_a = imap_account_record(
        id_a,
        "a@example.com",
        imap_a.port(),
        2525,
        cred_store.as_ref(),
    );
    let rec_b = imap_account_record(
        id_b,
        "b@example.com",
        imap_b.port(),
        2526,
        cred_store.as_ref(),
    );
    write_accounts_file(
        &accounts_file_path(&tmp.dir),
        &[rec_a.clone(), rec_b.clone()],
    )
    .unwrap();
    store
        .upsert_account(id_a, AccountKind::Imap, "a@example.com")
        .unwrap();
    store
        .upsert_account(id_b, AccountKind::Imap, "b@example.com")
        .unwrap();

    save_splits_atomic(
        &tmp.dir.join("splits.json"),
        &[SplitEntry {
            id: "inbox".to_string(),
            name: None,
            notify: Some(true),
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        }],
    )
    .unwrap();

    // Baseline sync both accounts.
    let t0 = now_ms() - 60_000;
    rt.block_on(imap_a.deliver_message(
        "INBOX",
        rfc5322(
            "X <x@example.com>",
            "a@example.com",
            "Base A",
            t0,
            "<ba@e>",
            "a",
        ),
        vec!["\\Seen".into()],
        vec![],
        None,
        t0,
    ));
    rt.block_on(imap_b.deliver_message(
        "INBOX",
        rfc5322(
            "Y <y@example.com>",
            "b@example.com",
            "Base B",
            t0,
            "<bb@e>",
            "b",
        ),
        vec!["\\Seen".into()],
        vec![],
        None,
        t0,
    ));
    let mgr = AccountManager::new(&tmp.dir, Arc::clone(&cred_store), store.clone()).unwrap();
    for (rec, acct_id, email) in [
        (&rec_a, id_a, "a@example.com"),
        (&rec_b, id_b, "b@example.com"),
    ] {
        let cfg = mgr.imap_config_for_record(rec, None, None).unwrap();
        let eng = SyncEngine::new(
            SyncEngineConfig::new(acct_id, AccountKind::Imap, email),
            Box::new(normie_sync::imap_provider::ImapProvider::new(cfg)),
            store.clone(),
            SyncObserver::default(),
        );
        rt.block_on(eng.start()).unwrap();
        rt.block_on(eng.sync_once()).unwrap();
        rt.block_on(eng.close());
    }
    let state_b_before = store.mailbox_state(id_b, "INBOX").unwrap().unwrap();
    store.close().unwrap();

    // Deliver fresh mail to both A and B, and stall B's UID FETCH.
    let t_new = now_ms();
    rt.block_on(imap_a.deliver_message(
        "INBOX",
        rfc5322(
            "Alice <alice@example.com>",
            "a@example.com",
            "Arrived A",
            t_new,
            "<na@e>",
            "a",
        ),
        vec![],
        vec![],
        None,
        t_new,
    ));
    rt.block_on(imap_b.deliver_message(
        "INBOX",
        rfc5322(
            "Bob <bob@example.com>",
            "b@example.com",
            "Stalled B",
            t_new,
            "<nb@e>",
            "b",
        ),
        vec![],
        vec![],
        None,
        t_new,
    ));

    let (stalled_rx, release_tx) = rt.block_on(imap_b.stall_next_command("UID FETCH"));
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

    // Fire cancellation as soon as Account B hits the stalled UID FETCH.
    std::thread::spawn(move || {
        let _ = stalled_rx.blocking_recv();
        let _ = cancel_tx.send(true);
    });

    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let badge_sink = Arc::new(RecordingBadgeSink::default());
    let started = Instant::now();
    let outcome = run_background_refresh(
        BackgroundRefreshConfig::new(tmp.dir.clone())
            .with_credential_store(cred_store.clone())
            .with_sync_runtime(Arc::clone(&rt))
            .with_notification_sink(notify_sink.clone())
            .with_badge_sink(badge_sink.clone())
            .with_now_ms(t_new),
        &cancel_rx,
    )
    .unwrap();
    let _ = release_tx.send(());

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancellation took too long"
    );
    assert!(outcome.canceled);
    // Partial progress from Account A is preserved and notified!
    assert_eq!(outcome.accounts_synced, 1);
    assert_eq!(notify_sink.posted().len(), 1);
    assert_eq!(notify_sink.posted()[0].body, "Arrived A");
    assert_eq!(badge_sink.latest(), Some(1));

    let check_store = Store::open(&db_path).unwrap();
    let inbox = check_store.unified_inbox(20).unwrap();
    assert!(inbox.iter().any(|r| r.subject == "Arrived A"));
    assert!(!inbox.iter().any(|r| r.subject == "Stalled B"));
    assert_eq!(
        check_store.mailbox_state(id_b, "INBOX").unwrap().unwrap(),
        state_b_before
    );
    check_store.close().unwrap();

    // Subsequent uncanceled refresh picks up Account B cleanly.
    let (_cancel_tx2, cancel_rx2) = tokio::sync::watch::channel(false);
    let outcome2 = run_background_refresh(
        BackgroundRefreshConfig::new(tmp.dir.clone())
            .with_credential_store(cred_store)
            .with_sync_runtime(rt)
            .with_notification_sink(notify_sink.clone())
            .with_badge_sink(badge_sink.clone())
            .with_now_ms(t_new),
        &cancel_rx2,
    )
    .unwrap();
    assert!(!outcome2.canceled);
    assert_eq!(badge_sink.latest(), Some(2));
    let check_store2 = Store::open(&db_path).unwrap();
    assert!(
        check_store2
            .unified_inbox(20)
            .unwrap()
            .iter()
            .any(|r| r.subject == "Stalled B")
    );
}

struct DeniedCredentialStore;

impl CredentialStore for DeniedCredentialStore {
    fn read(&self, _service: &str) -> Result<Option<StoredCredential>, CredentialStoreError> {
        Err(CredentialStoreError::Denied)
    }
    fn write(
        &self,
        _service: &str,
        _account: &str,
        _secret: &[u8],
    ) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Denied)
    }
    fn delete(&self, _service: &str) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Denied)
    }
}

#[test]
fn background_refresh_skips_denied_keychain_without_needs_sign_in_and_marks_invalid_grant() {
    let rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    // Part A: Denied Keychain (before first unlock) skips transiently without marking NeedsSignIn.
    let tmp_denied = TempDir::new("normie-bg-denied");
    let imap_id = "imap:locked@example.com@127.0.0.1";
    let imap_rec = imap_account_record(
        imap_id,
        "locked@example.com",
        1999,
        2525,
        &InMemoryCredentialStore::new(),
    );
    write_accounts_file(&accounts_file_path(&tmp_denied.dir), &[imap_rec]).unwrap();

    let (_tx_a, rx_a) = tokio::sync::watch::channel(false);
    let out_a = run_background_refresh(
        BackgroundRefreshConfig::new(tmp_denied.dir.clone())
            .with_credential_store(Arc::new(DeniedCredentialStore))
            .with_sync_runtime(Arc::clone(&rt)),
        &rx_a,
    )
    .unwrap();
    assert!(!out_a.canceled);
    assert_eq!(out_a.accounts_skipped_locked, 1);
    assert_eq!(
        read_accounts_file(&accounts_file_path(&tmp_denied.dir)).unwrap()[0].status,
        ElectronAccountStatus::Ok
    );

    // Part B: Gmail invalid_grant marks NeedsSignIn.
    let base_url = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let body = serde_json::json!({
                        "error": "invalid_grant",
                        "error_description": "Token has been expired or revoked."
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        format!("http://{addr}")
    });

    let tmp_oauth = TempDir::new("normie-bg-invalid-grant");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let gmail_id = "gmail:revoked@gmail.com";
    let expired_payload = serde_json::to_vec(&AccountSecretPayload::OAuthTokenSet {
        access_token: "stale-at".to_string(),
        refresh_token: "revoked-rt".to_string(),
        expires_at: 1_000, // expired
    })
    .unwrap();
    cred_store
        .write(&account_service_name(gmail_id), gmail_id, &expired_payload)
        .unwrap();
    write_accounts_file(
        &accounts_file_path(&tmp_oauth.dir),
        &[AccountRecord {
            id: gmail_id.to_string(),
            kind: AccountKind::Gmail,
            email: "revoked@gmail.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        }],
    )
    .unwrap();
    let google_client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.ios-test-bg")
            .unwrap()
            .with_base_url(&base_url);

    let (_tx_b, rx_b) = tokio::sync::watch::channel(false);
    let _out_b = run_background_refresh(
        BackgroundRefreshConfig::new(tmp_oauth.dir.clone())
            .with_credential_store(cred_store)
            .with_sync_runtime(rt)
            .with_google_client(google_client),
        &rx_b,
    )
    .unwrap();
    assert_eq!(
        read_accounts_file(&accounts_file_path(&tmp_oauth.dir)).unwrap()[0].status,
        ElectronAccountStatus::NeedsSignIn
    );
}

#[test]
fn notification_tap_deep_links_to_thread_reader_on_cold_and_warm_launch() {
    let tmp = TempDir::new("normie-notify-deeplink");
    // Pre-seed fake DB via an initial bootstrap so we know deterministic Thread keys.
    let seed_app =
        bootstrap_app_with_controller(IosBootstrapConfig::new(tmp.dir.clone()).with_use_fake(true))
            .unwrap()
            .0;
    let mut seed_rt = seed_app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    seed_rt.frame(0.0);
    let target_cold = seed_rt.state.rows[1].key.clone();
    let target_warm = seed_rt.state.rows[2].key.clone();
    drop(seed_rt);

    // 1. Cold launch: tap queued BEFORE bootstrap_app_with_controller / headless_runtime runs!
    queue_cold_notification_tap(&target_cold);
    let (app, controller) =
        bootstrap_app_with_controller(IosBootstrapConfig::new(tmp.dir.clone()).with_use_fake(true))
            .unwrap();
    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(target_cold.as_str()),
        "cold-launch notification tap must deep-link straight to the Thread Reader"
    );
    assert!(rt.state.reader_host.last_html_snapshot().is_some());
    assert!(rt.find("reader-back").is_some());

    // 2. Warm launch: close Reader, open Settings, then tap another notification.
    rt.state.close_reader(None);
    rt.state
        .open_settings(normie_app::ui::settings::SettingsTab::Appearance);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.settings_open);

    controller.handle_notification_tap(&target_warm);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.settings_open);
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(target_warm.as_str()),
        "warm-launch notification tap must deep-link straight to the Thread Reader"
    );
    assert!(rt.state.reader_host.last_html_snapshot().is_some());
}

#[test]
fn background_refresh_reconciles_64_nearest_scheduled_notifications_and_drops_answered_reminders() {
    let rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());
    let mut imap_state = MockImapState::generic_imap();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("pw".to_string());
    let imap = rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();
    let smtp = rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::PlainOrLogin {
                user: "ada@example.com".to_string(),
                password: "pw".to_string(),
            },
        }))
        .unwrap();

    let tmp = TempDir::new("normie-bg-scheduled-cap");
    let db_path = tmp.dir.join("normie.sqlite");
    let store = Store::open(&db_path).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let acct_id = "imap:ada@example.com@127.0.0.1";
    let rec = imap_account_record(
        acct_id,
        "ada@example.com",
        imap.port(),
        smtp.port(),
        cred_store.as_ref(),
    );
    write_accounts_file(&accounts_file_path(&tmp.dir), std::slice::from_ref(&rec)).unwrap();
    store
        .upsert_account(acct_id, AccountKind::Imap, "ada@example.com")
        .unwrap();

    let t0 = now_ms();
    // Deliver 75 messages: 40 inbound for Snoozes, 35 sent for future Reminders.
    for i in 0..75u32 {
        let is_snooze = i < 40;
        let from = if is_snooze {
            format!("Sender {i} <s{i}@example.com>")
        } else {
            "ada@example.com".to_string()
        };
        let to = if is_snooze {
            "ada@example.com".to_string()
        } else {
            format!("peer{i}@example.com")
        };
        let raw = rfc5322(
            &from,
            &to,
            &format!("Item {i:02}"),
            t0 - 100_000 + i64::from(i) * 100,
            &format!("<bg-cap-{i}@example.com>"),
            "Body",
        );
        let mailbox = if is_snooze { "INBOX" } else { "Sent" };
        rt.block_on(imap.deliver_message(
            mailbox,
            raw,
            vec!["\\Seen".to_string()],
            vec![],
            None,
            t0 - 100_000,
        ));
    }

    // Baseline sync so all 75 threads/messages exist locally.
    let mgr = AccountManager::new(&tmp.dir, Arc::clone(&cred_store), store.clone()).unwrap();
    let imap_cfg = mgr.imap_config_for_record(&rec, None, None).unwrap();
    let baseline = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Imap, "ada@example.com"),
        Box::new(normie_sync::imap_provider::ImapProvider::new(imap_cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    rt.block_on(baseline.start()).unwrap();
    rt.block_on(baseline.sync_once()).unwrap();
    rt.block_on(baseline.close());

    // Snooze the 40 inbox threads and add 35 future reminders.
    let inbox_rows = store.unified_inbox(100).unwrap();
    assert_eq!(inbox_rows.len(), 40);
    for (idx, row) in inbox_rows.iter().enumerate() {
        let wake_at = t0 + 60_000 + (idx as i64) * 10_000;
        store
            .record_action(&row.key, &ThreadAction::Snooze { until: wake_at }, t0, 0)
            .unwrap();
    }
    for i in 40..75u32 {
        let due_at = t0 + 65_000 + i64::from(i - 40) * 10_000;
        store
            .upsert_reminder(acct_id, &format!("<bg-cap-{i}@example.com>"), due_at)
            .unwrap();
    }

    // Deliver an inbound reply to <bg-cap-40@example.com> into INBOX so background refresh
    // auto-cancels that reminder during sync before reconciling.
    let reply_raw = rfc5322(
        "Peer 40 <peer40@example.com>",
        "ada@example.com",
        "Re: Item 40",
        t0 + 1_000,
        "<reply-40@example.com>",
        "Got it!",
    );
    let reply_with_irt = format!(
        "In-Reply-To: <bg-cap-40@example.com>\r\n{}",
        String::from_utf8(reply_raw).unwrap()
    )
    .into_bytes();
    rt.block_on(imap.deliver_message("INBOX", reply_with_irt, vec![], vec![], None, t0 + 1_000));
    store.close().unwrap();

    let sched_sink = Arc::new(RecordingScheduledNotificationSink::default());
    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let badge_sink = Arc::new(RecordingBadgeSink::default());
    let (_tx, cancel_rx) = tokio::sync::watch::channel(false);

    let outcome = run_background_refresh(
        BackgroundRefreshConfig::new(tmp.dir.clone())
            .with_credential_store(cred_store)
            .with_sync_runtime(rt)
            .with_notification_sink(notify_sink)
            .with_badge_sink(badge_sink)
            .with_scheduled_notification_sink(sched_sink.clone())
            .with_now_ms(t0 + 2_000),
        &cancel_rx,
    )
    .unwrap();

    assert_eq!(
        outcome.scheduled_notifications,
        MAX_IOS_SCHEDULED_NOTIFICATIONS
    );
    let pending = sched_sink.pending();
    assert_eq!(pending.len(), 64);
    assert!(
        pending
            .iter()
            .all(|n| !n.id.contains("bg-cap-40@example.com")),
        "auto-cancelled reminder must be excluded from scheduled notifications"
    );
    assert!(
        pending
            .iter()
            .any(|n| n.kind == ScheduledNotificationKind::Snooze)
    );
    assert!(
        pending
            .iter()
            .any(|n| n.kind == ScheduledNotificationKind::Reminder)
    );
    assert!(pending.windows(2).all(|w| w[0].due_at_ms <= w[1].due_at_ms));
}
