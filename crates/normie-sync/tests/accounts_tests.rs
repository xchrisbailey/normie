use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::{AccountKind, AccountStatus};
use normie_core::safe_storage::{
    AccountIdentityRecord, AccountRecord, AccountSecretPayload, ElectronAccountStatus,
    accounts_file_path, parse_account_secret, read_accounts_file, write_accounts_file,
};
use normie_core::store::Store;
use normie_sync::accounts::{
    AccountManager, AccountSetupError, LiveAccountVerifier, PasswordAccountInput, PasswordProvider,
    SecurityMode, ServerEndpointInput, account_id_for_password, validate_password_account,
};
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::oauth::OAuthTokenSet;
use normie_sync::sync_engine::{SyncEngineConfig, SyncObserver};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempEnv {
    dir: std::path::PathBuf,
    db: std::path::PathBuf,
}

impl TempEnv {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-accounts-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct MockSmtpServer {
    port: u16,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockSmtpServer {
    async fn start(expected_user: &str, expected_pass: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let exp_user = expected_user.to_string();
        let exp_pass = expected_pass.to_string();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { break };
                        let u = exp_user.clone();
                        let p = exp_pass.clone();
                        tokio::spawn(async move {
                            let (rh, mut wh) = stream.split();
                            let mut reader = BufReader::new(rh);
                            let _ = wh.write_all(b"220 mock.smtp.local ESMTP ready\r\n").await;
                            let _ = wh.flush().await;
                            let mut line = String::new();
                            loop {
                                line.clear();
                                match reader.read_line(&mut line).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                                let trimmed = line.trim();
                                let upper = trimmed.to_ascii_uppercase();
                                if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                                    let _ = wh.write_all(b"250-mock.smtp.local\r\n250 AUTH PLAIN LOGIN\r\n").await;
                                } else if upper.starts_with("AUTH PLAIN ") {
                                    let b64 = trimmed["AUTH PLAIN ".len()..].trim();
                                    let decoded = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64).unwrap_or_default();
                                    let parts: Vec<&[u8]> = decoded.split(|&b| b == 0).collect();
                                    let ok = parts.len() >= 3
                                        && parts[1] == u.as_bytes()
                                        && parts[2] == p.as_bytes();
                                    if ok {
                                        let _ = wh.write_all(b"235 2.7.0 Authentication successful\r\n").await;
                                    } else {
                                        let _ = wh.write_all(b"535 5.7.8 Authentication credentials invalid\r\n").await;
                                    }
                                } else if upper == "AUTH PLAIN" {
                                    let _ = wh.write_all(b"334 \r\n").await;
                                    let _ = wh.flush().await;
                                    line.clear();
                                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                                        break;
                                    }
                                    let decoded = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, line.trim()).unwrap_or_default();
                                    let parts: Vec<&[u8]> = decoded.split(|&b| b == 0).collect();
                                    let ok = parts.len() >= 3
                                        && parts[1] == u.as_bytes()
                                        && parts[2] == p.as_bytes();
                                    if ok {
                                        let _ = wh.write_all(b"235 2.7.0 Authentication successful\r\n").await;
                                    } else {
                                        let _ = wh.write_all(b"535 5.7.8 Authentication credentials invalid\r\n").await;
                                    }
                                } else if upper == "QUIT" {
                                    let _ = wh.write_all(b"221 2.0.0 Bye\r\n").await;
                                    let _ = wh.flush().await;
                                    break;
                                } else {
                                    let _ = wh.write_all(b"250 OK\r\n").await;
                                }
                                let _ = wh.flush().await;
                            }
                        });
                    }
                }
            }
        });

        Self {
            port,
            shutdown: Some(tx),
        }
    }
}

impl Drop for MockSmtpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

#[test]
fn validates_icloud_and_generic_imap_inputs() {
    let bad_icloud = validate_password_account(&PasswordAccountInput {
        provider: PasswordProvider::Icloud,
        email: "ada@gmail.com".to_string(),
        user: None,
        password: "secret".to_string(),
        imap: None,
        smtp: None,
        saves_sent: false,
    });
    assert!(
        matches!(bad_icloud, Err(AccountSetupError::Field { ref field, .. }) if field == "email")
    );

    let icloud = validate_password_account(&PasswordAccountInput {
        provider: PasswordProvider::Icloud,
        email: "ada@icloud.com".to_string(),
        user: None,
        password: "app-pw".to_string(),
        imap: None,
        smtp: None,
        saves_sent: false,
    })
    .unwrap();
    assert_eq!(icloud.imap.host, "imap.mail.me.com");
    assert_eq!(icloud.imap.port, 993);
    assert_eq!(icloud.smtp.host, "smtp.mail.me.com");
    assert_eq!(icloud.smtp.port, 587);
    assert_eq!(
        account_id_for_password(&icloud),
        "icloud:ada@icloud.com@imap.mail.me.com"
    );

    let plaintext_remote = validate_password_account(&PasswordAccountInput {
        provider: PasswordProvider::Imap,
        email: "ada@example.com".to_string(),
        user: None,
        password: "pw".to_string(),
        imap: Some(ServerEndpointInput {
            host: "mail.example.com".to_string(),
            port: 143,
            security: SecurityMode::None,
        }),
        smtp: Some(ServerEndpointInput {
            host: "smtp.example.com".to_string(),
            port: 587,
            security: SecurityMode::StartTls,
        }),
        saves_sent: false,
    });
    assert!(matches!(
        plaintext_remote,
        Err(AccountSetupError::Field { ref field, .. }) if field == "imap.security"
    ));
}

#[tokio::test]
async fn onboarding_verifies_imap_and_smtp_persists_syncs_and_removes_cleanly() {
    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("correct-pass".to_string());
    let imap = MockImapServer::start_with_state(imap_state).await.unwrap();
    let msg_raw = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nSubject: Welcome\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <w1@example.com>\r\n\r\nHello Ada!\r\n".to_vec();
    imap.deliver_message("INBOX", msg_raw, vec![], vec![], None, now_ms())
        .await;

    let smtp = MockSmtpServer::start("ada@example.com", "correct-pass").await;

    let env = TempEnv::new("onboard");
    let store = Store::open(&env.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&env.dir, cred_store.clone(), store.clone()).unwrap();
    let verifier = LiveAccountVerifier::default();

    // 1. Wrong password rejected at IMAP stage; nothing persisted
    let wrong_pw = PasswordAccountInput {
        provider: PasswordProvider::Imap,
        email: "ada@example.com".to_string(),
        user: None,
        password: "wrong-password".to_string(),
        imap: Some(ServerEndpointInput {
            host: "127.0.0.1".to_string(),
            port: imap.port(),
            security: SecurityMode::None,
        }),
        smtp: Some(ServerEndpointInput {
            host: "127.0.0.1".to_string(),
            port: smtp.port,
            security: SecurityMode::None,
        }),
        saves_sent: false,
    };
    let err = mgr
        .add_or_reauth_password(wrong_pw, &verifier)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AccountSetupError::Verify(_)),
        "expected verify error, got {err:?}"
    );
    assert!(mgr.list_accounts().is_empty());
    assert!(
        read_accounts_file(&accounts_file_path(&env.dir))
            .unwrap()
            .is_empty()
    );

    // 2. Correct password succeeds against both IMAP and SMTP
    let good_input = PasswordAccountInput {
        provider: PasswordProvider::Imap,
        email: "ada@example.com".to_string(),
        user: None,
        password: "correct-pass".to_string(),
        imap: Some(ServerEndpointInput {
            host: "127.0.0.1".to_string(),
            port: imap.port(),
            security: SecurityMode::None,
        }),
        smtp: Some(ServerEndpointInput {
            host: "127.0.0.1".to_string(),
            port: smtp.port,
            security: SecurityMode::None,
        }),
        saves_sent: false,
    };
    let record = mgr
        .add_or_reauth_password(good_input, &verifier)
        .await
        .unwrap();
    assert_eq!(record.id, "imap:ada@example.com@127.0.0.1");
    assert_eq!(record.status, ElectronAccountStatus::Ok);

    // Check CredentialStore + accounts.json
    let cred = cred_store
        .read(&account_service_name(&record.id))
        .unwrap()
        .expect("password must be stored in CredentialStore");
    assert!(matches!(
        parse_account_secret(cred.secret()).unwrap(),
        AccountSecretPayload::Password { password } if password == "correct-pass"
    ));
    let on_disk = read_accounts_file(&accounts_file_path(&env.dir)).unwrap();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].id, record.id);

    // 3. Start sync for the onboarded account and verify message arrives in Unified Inbox
    let inbox_notified = Arc::new(tokio::sync::Notify::new());
    let inbox_notified_c = Arc::clone(&inbox_notified);
    let observer = SyncObserver {
        on_inbox_changed: Arc::new(move |_| {
            inbox_notified_c.notify_one();
        }),
        ..SyncObserver::default()
    };
    let sync_cfg = SyncEngineConfig {
        poll_interval: Duration::from_secs(60),
        debounce: Duration::from_millis(20),
        backoff_base: Duration::from_millis(20),
        ..SyncEngineConfig::new(&record.id, AccountKind::Imap, &record.email)
    };
    let _engine = mgr
        .start_sync_for_record(&record, sync_cfg, observer, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), inbox_notified.notified())
        .await
        .expect("background sync did not populate Unified Inbox in time");
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);

    // 4. Remove account: stops sync task, removes credential, removes SQLite rows & accounts.json
    mgr.remove_account(&record.id).await.unwrap();
    assert!(mgr.list_accounts().is_empty());
    assert!(
        read_accounts_file(&accounts_file_path(&env.dir))
            .unwrap()
            .is_empty()
    );
    assert!(
        cred_store
            .read(&account_service_name(&record.id))
            .unwrap()
            .is_none()
    );
    assert!(store.unified_inbox(10).unwrap().is_empty());
}

#[tokio::test]
async fn reauth_restores_needs_sign_in_for_gmail_and_imap_accounts() {
    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("bob@example.com".to_string());
    imap_state.expected_password = Some("new-secret".to_string());
    let imap = MockImapServer::start_with_state(imap_state).await.unwrap();
    let smtp = MockSmtpServer::start("bob@example.com", "new-secret").await;

    let env = TempEnv::new("reauth");
    let imap_id = "imap:bob@example.com@127.0.0.1";
    let gmail_id = "gmail:bob@gmail.com";
    write_accounts_file(
        &accounts_file_path(&env.dir),
        &[
            AccountRecord {
                id: imap_id.to_string(),
                kind: AccountKind::Imap,
                email: "bob@example.com".to_string(),
                status: ElectronAccountStatus::NeedsSignIn,
                identities: Some(vec![AccountIdentityRecord {
                    name: Some("Bob".to_string()),
                    address: "bob@example.com".to_string(),
                }]),
                settings: Some(serde_json::json!({
                    "provider": "imap",
                    "email": "bob@example.com",
                    "user": "bob@example.com",
                    "imap": { "host": "127.0.0.1", "port": imap.port(), "security": "none" },
                    "smtp": { "host": "127.0.0.1", "port": smtp.port, "security": "none" },
                    "savesSent": false
                })),
            },
            AccountRecord {
                id: gmail_id.to_string(),
                kind: AccountKind::Gmail,
                email: "bob@gmail.com".to_string(),
                status: ElectronAccountStatus::NeedsSignIn,
                identities: None,
                settings: None,
            },
        ],
    )
    .unwrap();

    let store = Store::open(&env.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&env.dir, cred_store.clone(), store.clone()).unwrap();
    let verifier = LiveAccountVerifier::default();

    assert_eq!(
        mgr.list_accounts()
            .iter()
            .filter(|a| a.status == AccountStatus::NeedsSignIn)
            .count(),
        2
    );

    // Re-auth IMAP account with new password
    let updated_imap = mgr
        .reauth_password(imap_id, "new-secret", &verifier)
        .await
        .unwrap();
    assert_eq!(updated_imap.status, ElectronAccountStatus::Ok);
    assert_eq!(updated_imap.identities.as_ref().map(|v| v.len()), Some(1));

    // Re-auth Gmail account with fresh OAuth tokens
    let updated_gmail = mgr
        .upsert_gmail_tokens(
            "bob@gmail.com",
            OAuthTokenSet {
                access_token: "fresh-at".to_string(),
                refresh_token: "fresh-rt".to_string(),
                expires_at: now_ms() + 3_600_000,
            },
        )
        .unwrap();
    assert_eq!(updated_gmail.status, ElectronAccountStatus::Ok);

    assert!(
        mgr.list_accounts()
            .iter()
            .all(|a| a.status == AccountStatus::Connected)
    );
    assert!(
        cred_store
            .read(&account_service_name(gmail_id))
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn search_server_includes_post_startup_registered_accounts() {
    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("late@example.com".to_string());
    imap_state.expected_password = Some("late-pass".to_string());
    let imap = MockImapServer::start_with_state(imap_state).await.unwrap();
    let old_ms = 1_735_689_600_000; // before 90-day sync window
    imap.deliver_message(
        "Archive",
        "From: Ada <ada@example.com>\r\n\
         To: Late <late@example.com>\r\n\
         Subject: Older Needles\r\n\
         Date: Wed, 01 Jan 2025 10:00:00 +0000\r\n\
         Message-ID: <old-needle@example.com>\r\n\
         \r\n\
         Searching for older-needle-token in Archive.\r\n"
            .as_bytes()
            .to_vec(),
        vec!["\\Seen".to_string()],
        vec![],
        None,
        old_ms,
    )
    .await;
    let smtp = MockSmtpServer::start("late@example.com", "late-pass").await;

    let env = TempEnv::new("search_post_startup");
    let store = Store::open(&env.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    // 0 accounts at launch
    let mgr = AccountManager::new(&env.dir, cred_store, store.clone()).unwrap();
    assert!(mgr.list_accounts().is_empty());

    let sq = normie_sync::provider::server_query("older-needle-token").unwrap();
    assert_eq!(mgr.search_server(&sq, None).await.unwrap(), 0);

    // Onboard account post-startup and start its SyncEngine via AccountManager
    let record = mgr
        .add_or_reauth_password(
            PasswordAccountInput {
                provider: PasswordProvider::Imap,
                email: "late@example.com".to_string(),
                user: None,
                password: "late-pass".to_string(),
                imap: Some(ServerEndpointInput {
                    host: "127.0.0.1".to_string(),
                    port: imap.port(),
                    security: SecurityMode::None,
                }),
                smtp: Some(ServerEndpointInput {
                    host: "127.0.0.1".to_string(),
                    port: smtp.port,
                    security: SecurityMode::None,
                }),
                saves_sent: false,
            },
            &LiveAccountVerifier::default(),
        )
        .await
        .unwrap();

    let sync_cfg = SyncEngineConfig {
        poll_interval: Duration::from_secs(60),
        debounce: Duration::from_millis(20),
        backoff_base: Duration::from_millis(20),
        ..SyncEngineConfig::new(&record.id, AccountKind::Imap, &record.email)
    };
    let _engine = mgr
        .start_sync_for_record(&record, sync_cfg, SyncObserver::default(), None)
        .await
        .unwrap();

    // Non-matching account filter yields 0; matching or None yields 1
    assert_eq!(
        mgr.search_server(&sq, Some("imap:other@example.com"))
            .await
            .unwrap(),
        0
    );
    assert_eq!(mgr.search_server(&sq, None).await.unwrap(), 1);
    assert_eq!(
        store.search("older-needle-token", None, 20).unwrap().len(),
        1
    );

    mgr.stop_all_syncs().await;
}

#[tokio::test]
async fn trigger_sync_all_pulls_mail_that_idle_and_polling_have_not_delivered() {
    use normie_sync::imap_provider::{ImapAuth, ImapConfig, ImapProvider, ImapSecurity};
    use normie_sync::sync_engine::SyncEngine;

    let imap = MockImapServer::start_icloud().await.unwrap();
    let env = TempEnv::new("trigger_sync_all");
    let store = Store::open(&env.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&env.dir, cred_store, store.clone()).unwrap();

    let acct_id = "imap:me@icloud.com";
    let engine = Arc::new(SyncEngine::new(
        SyncEngineConfig {
            poll_interval: Duration::from_secs(3600),
            ..SyncEngineConfig::new(acct_id, AccountKind::Imap, "me@icloud.com")
        },
        Box::new(ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: imap.port(),
            security: ImapSecurity::Plaintext,
            user: "me@icloud.com".to_string(),
            auth: ImapAuth::Password("pw".to_string()),
            saves_sent: false,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        })),
        store.clone(),
        SyncObserver::default(),
    ));
    engine.start().await.unwrap();
    engine.sync_once().await.unwrap();
    mgr.register_sync_handle(acct_id, Arc::clone(&engine).spawn_live())
        .await;
    // Let the live loop reach its select before delivering, so nothing but the trigger can sync.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Archive is synced but not the IDLE-watched mailbox, so no push announces this message.
    imap.deliver_message(
        "Archive",
        b"From: Ada <ada@example.com>\r\nTo: me@icloud.com\r\nSubject: forcedsynctoken\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <forced-1@example.com>\r\n\r\nHi\r\n".to_vec(),
        vec![],
        vec![],
        None,
        now_ms(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        store
            .search("forcedsynctoken", None, 20)
            .unwrap()
            .is_empty()
    );

    assert_eq!(mgr.trigger_sync_all(), vec![acct_id.to_string()]);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while store
        .search("forcedsynctoken", None, 20)
        .unwrap()
        .is_empty()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "forced sync did not pull the new message"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    mgr.stop_all_syncs().await;
    store.close().unwrap();
}
