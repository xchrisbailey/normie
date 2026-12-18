use normie_app::app::{NormieApp, app_spec};
use normie_app::ui::settings::SettingsTab;
use normie_core::config::{Appearance, ColorMode};
use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::domain::{AccountKind, AccountStatus};
use normie_core::safe_storage::{
    AccountRecord, ElectronAccountStatus, accounts_file_path, read_accounts_file,
    write_accounts_file,
};
use normie_core::store::Store;
use normie_sync::accounts::{
    AccountManager, AccountSetupError, AccountVerifier, PasswordAccountSettings,
};
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::oauth::{GoogleClientConfig, OAuthTokenSet};
use rune::{App, Env, Key, KeyEvent, Mods};
use rusqlite::params;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempAppDir {
    dir: PathBuf,
    db: PathBuf,
    settings_path: PathBuf,
    themes_dir: PathBuf,
}

impl TempAppDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-acct-test-{name}-{}-{id}",
            std::process::id()
        ));
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let db = dir.join("normie.sqlite");
        let settings_path = dir.join("settings.json");
        Self {
            dir,
            db,
            settings_path,
            themes_dir,
        }
    }
}

impl Drop for TempAppDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init overrides AppSpec::init")
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, text: &str) {
    for ch in text.chars() {
        let s = ch.to_string();
        rt.key(KeyEvent {
            key: Key::Text(s),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
}

fn send_key(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

struct MockImapOnlyVerifier;

#[async_trait::async_trait]
impl AccountVerifier for MockImapOnlyVerifier {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError> {
        // Verify real ImapProvider login against MockImapServer, skipping SMTP so unit test only needs MockImapServer.
        use normie_sync::imap_provider::{ImapAuth, ImapConfig, ImapProvider};
        use normie_sync::provider::AsyncMailProvider;
        let mut imap = ImapProvider::new(ImapConfig {
            host: settings.imap.host.clone(),
            port: settings.imap.port,
            security: settings.imap.security.into(),
            user: settings.user.clone(),
            auth: ImapAuth::Password(password.to_string()),
            saves_sent: settings.saves_sent,
            tls_config: None,
            idle_timeout: std::time::Duration::from_secs(10),
        });
        imap.connect()
            .await
            .map_err(|e| AccountSetupError::Verify(e.to_string()))?;
        let _ = imap.close().await;
        Ok(())
    }
}

#[test]
fn add_imap_account_reauth_and_remove_account_in_settings_ui() {
    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("secret-1".to_string());
    let imap = rt_tokio
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let tmp = TempAppDir::new("imap-ui");
    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&tmp.dir, cred_store.clone(), store.clone()).unwrap();

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let mgr_init = mgr.clone();
    let cred_init = cred_store.clone();
    let rt_init = Arc::clone(&rt_tokio);

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .unwrap()
            .with_credential_store(cred_init)
            .with_account_manager(mgr_init)
            .with_account_verifier(Arc::new(MockImapOnlyVerifier))
            .with_sync_runtime(rt_init)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // 1. Open Settings -> Accounts tab
    rt.try_click("settings-open-btn").unwrap();
    rt.try_click("settings-tab-accounts").unwrap();
    assert_eq!(rt.state.settings_tab, SettingsTab::Accounts);
    assert!(rt.find("settings-add-imap").is_some());

    // 2. Open Add IMAP Account modal
    rt.try_click("settings-add-imap").unwrap();
    assert!(rt.find("add-account-modal").is_some());

    // Fill fields with wrong password first
    rt.try_click("add-account-email").unwrap();
    send_text(&mut rt, "ada@example.com");
    rt.try_click("add-account-password").unwrap();
    send_text(&mut rt, "wrong");
    rt.try_click("add-account-imap-host").unwrap();
    send_text(&mut rt, "127.0.0.1");
    rt.try_click("add-account-imap-port").unwrap();
    for _ in 0..5 {
        send_key(&mut rt, Key::Backspace);
    }
    send_text(&mut rt, &imap.port().to_string());
    rt.try_click("add-account-imap-sec-none").unwrap();
    rt.try_click("add-account-smtp-host").unwrap();
    send_text(&mut rt, "127.0.0.1");
    rt.try_click("add-account-smtp-sec-none").unwrap();

    rt.try_click("add-account-submit").unwrap();
    assert!(
        rt.state.add_account.open,
        "modal must stay open on auth failure"
    );
    assert!(rt.find("add-account-error").is_some());

    // Fix password and submit again
    rt.try_click("add-account-password").unwrap();
    for _ in 0..10 {
        send_key(&mut rt, Key::Backspace);
    }
    send_text(&mut rt, "secret-1");
    rt.try_click("add-account-submit").unwrap();

    assert!(!rt.state.add_account.open, "modal should close on success");
    let acct_id = "imap:ada@example.com@127.0.0.1";
    assert!(
        rt.state
            .accounts
            .iter()
            .any(|a| a.id == acct_id && a.status == AccountStatus::Connected)
    );
    assert!(rt.find(&format!("settings-account-{acct_id}")).is_some());
    assert!(
        cred_store
            .read(&account_service_name(acct_id))
            .unwrap()
            .is_some()
    );

    // Insert a thread into SQLite for this account to verify Unified Inbox cleanup on removal
    rt.state
        .store
        .with_writer_for_test(move |conn| {
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                 VALUES (?1, 't-1', 'Test Thread', 'Grace', 5000, 'hi', 1, 1, 1)",
                params![acct_id],
            )?;
            Ok(())
        })
        .unwrap();
    rt.state.refresh_inbox().unwrap();
    assert_eq!(rt.state.rows.len(), 1);

    // 3. Simulate needs-sign-in and test re-auth via UI
    mgr.mark_needs_sign_in(acct_id).unwrap();
    rt.state.accounts[0].status = AccountStatus::NeedsSignIn;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    rt.try_click(&format!("settings-account-reauth-{acct_id}"))
        .unwrap();
    assert!(rt.find("add-account-modal").is_some());
    rt.try_click("add-account-password").unwrap();
    send_text(&mut rt, "secret-1");
    rt.try_click("add-account-submit").unwrap();
    assert!(!rt.state.add_account.open);
    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);

    // 4. Remove account via Settings UI confirmation
    rt.try_click(&format!("settings-account-remove-{acct_id}"))
        .unwrap();
    rt.try_click(&format!("settings-account-remove-confirm-{acct_id}"))
        .unwrap();

    assert!(rt.state.accounts.is_empty());
    assert!(rt.state.rows.is_empty());
    assert!(
        cred_store
            .read(&account_service_name(acct_id))
            .unwrap()
            .is_none()
    );
    assert!(
        read_accounts_file(&accounts_file_path(&tmp.dir))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn gmail_oauth_sign_in_and_reauth_flow_against_local_mock_server() {
    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );

    let base_url = rt_tokio.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let line = req.lines().next().unwrap_or("");
                    let body = if line.starts_with("POST /token") {
                        serde_json::json!({
                            "access_token": "mock-at",
                            "refresh_token": "mock-rt",
                            "expires_in": 3600
                        })
                        .to_string()
                    } else if line.starts_with("GET /gmail/v1/users/me/profile") {
                        serde_json::json!({ "emailAddress": "grace@gmail.com" }).to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        format!("http://{addr}")
    });

    let tmp = TempAppDir::new("gmail-ui");
    write_accounts_file(
        &accounts_file_path(&tmp.dir),
        &[AccountRecord {
            id: "gmail:grace@gmail.com".to_string(),
            kind: AccountKind::Gmail,
            email: "grace@gmail.com".to_string(),
            status: ElectronAccountStatus::NeedsSignIn,
            identities: None,
            settings: None,
        }],
    )
    .unwrap();

    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let mgr = AccountManager::new(&tmp.dir, cred_store.clone(), store.clone()).unwrap();
    let accounts = mgr.list_accounts();

    let client = GoogleClientConfig::from_json_str(
        r#"{"installed":{"client_id":"cid","client_secret":"csec"}}"#,
    )
    .unwrap()
    .with_base_url(&base_url);

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let rt_init = Arc::clone(&rt_tokio);
    let cred_init = cred_store.clone();
    let mgr_init = mgr.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .unwrap()
            .with_accounts(accounts)
            .with_credential_store(cred_init)
            .with_account_manager(mgr_init)
            .with_google_client(client)
            .with_sync_runtime(rt_init)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(rt.find("needs-sign-in-banner").is_some());

    // Simulate clicking retry-sign-in-gmail:grace@gmail.com -> starts loopback listener & sets last_opened_url
    rt.try_click("retry-sign-in-gmail:grace@gmail.com").unwrap();
    let auth_url = rt
        .state
        .last_opened_url
        .clone()
        .expect("OAuth must build and record authorization URL");
    let parsed = url::Url::parse(&auth_url).unwrap();
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    let redirect_uri = params.get("redirect_uri").unwrap().clone();
    let state = params.get("state").unwrap().clone();

    // Simulate browser completing redirect back to loopback
    rt_tokio.block_on(async {
        let http = reqwest::Client::new();
        let res = http
            .get(format!("{redirect_uri}/?code=code-ok&state={state}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
    });

    // Complete pending background OAuth if running on async task, or wait briefly for state update
    rt.state.poll_pending_account_tasks();
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);
    assert!(rt.find("needs-sign-in-banner").is_none());
    assert!(
        cred_store
            .read(&account_service_name("gmail:grace@gmail.com"))
            .unwrap()
            .is_some()
    );
}

#[test]
fn needs_sign_in_banner_stacks_multiple_accounts_within_column_bounds() {
    use normie_core::config::ColumnWidth;
    use normie_core::domain::Account;
    use std::collections::BTreeMap;

    let tmp = TempAppDir::new("banner-geom");
    let store = Store::open(&tmp.db).unwrap();
    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();

    let accounts = vec![
        Account {
            id: "gmail:chris@ghostly.io".to_string(),
            kind: AccountKind::Gmail,
            email: "chris@ghostly.io".to_string(),
            status: AccountStatus::NeedsSignIn,
            identities: vec![],
        },
        Account {
            id: "imap:chrisxbailey@icloud.com".to_string(),
            kind: AccountKind::Imap,
            email: "chrisxbailey@icloud.com".to_string(),
            status: AccountStatus::NeedsSignIn,
            identities: vec![],
        },
    ];
    let mut errors = BTreeMap::new();
    errors.insert(
        "gmail:chris@ghostly.io".to_string(),
        "unexpected Keychain account `normie Key` for `normie Safe Storage` with extra explanation"
            .to_string(),
    );
    errors.insert(
        "imap:chrisxbailey@icloud.com".to_string(),
        "unexpected Keychain account `normie Key` for `normie Safe Storage` with extra explanation"
            .to_string(),
    );

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .unwrap()
            .with_accounts(accounts)
            .with_sign_in_errors(errors)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    for (expected_w, col_width) in [
        (720.0_f32, ColumnWidth::Standard),
        (600.0_f32, ColumnWidth::Narrow),
    ] {
        rt.state.appearance.width = col_width;
        rt.invalidate();
        rt.frame(0.05);

        let (banner, _) = rt
            .presented("needs-sign-in-banner")
            .expect("needs-sign-in-banner");
        assert!(
            (banner[2] - expected_w).abs() < 1.0,
            "{col_width:?}: expected banner width {expected_w}, got {}",
            banner[2]
        );
        let (b1, _) = rt
            .presented("retry-sign-in-gmail:chris@ghostly.io")
            .expect("first sign-in button");
        let (b2, _) = rt
            .presented("retry-sign-in-imap:chrisxbailey@icloud.com")
            .expect("second sign-in button");
        for (name, r) in [("b1", b1), ("b2", b2)] {
            assert!(
                r[0] >= banner[0] && r[0] + r[2] <= banner[0] + banner[2] + 0.5,
                "{col_width:?} {name} overflowed banner: {r:?} vs {banner:?}"
            );
        }
        assert!(
            b1[1] + b1[3] <= b2[1] + 0.5,
            "{col_width:?} sign-in rows must stack vertically without overlapping: {b1:?} vs {b2:?}"
        );
    }
}

#[test]
fn mobile_external_gmail_oauth_onboards_and_handles_cancel_without_client_secret() {
    use std::sync::Mutex;

    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );

    let captured_token_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_token_bodies_c = Arc::clone(&captured_token_bodies);
    let base_url = rt_tokio.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { break };
                let bodies = Arc::clone(&captured_token_bodies_c);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let line = req.lines().next().unwrap_or("");
                    let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                    let body = if line.starts_with("POST /token") {
                        bodies.lock().unwrap().push(body_part);
                        serde_json::json!({
                            "access_token": "ios-at",
                            "refresh_token": "ios-rt",
                            "expires_in": 3600
                        })
                        .to_string()
                    } else if line.starts_with("GET /gmail/v1/users/me/profile") {
                        serde_json::json!({ "emailAddress": "ios.grace@gmail.com" }).to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        format!("http://{addr}")
    });

    let tmp = TempAppDir::new("mobile-gmail-onboard");
    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.ios-app-1")
            .unwrap()
            .with_base_url(&base_url);
    let mgr = AccountManager::new(&tmp.dir, cred_store.clone(), store.clone())
        .unwrap()
        .with_google_client(client.clone());

    let launched_auth: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let launched_auth_c = Arc::clone(&launched_auth);

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let cred_init = cred_store.clone();
    let mgr_init = mgr.clone();
    let rt_init = Arc::clone(&rt_tokio);

    let mut rt = App::new(app_spec(placeholder_init))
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
            .with_credential_store(cred_init)
            .with_account_manager(mgr_init)
            .with_google_client(client)
            .with_sync_runtime(rt_init)
            .with_external_oauth_starter(Arc::new(move |auth_url, scheme| {
                launched_auth_c
                    .lock()
                    .unwrap()
                    .push((auth_url.to_string(), scheme.to_string()));
                Ok(())
            }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let (gmail_btn_rect, _) = rt
        .presented("onboarding-add-gmail")
        .expect("onboarding-add-gmail button");
    assert!(gmail_btn_rect[3] >= 44.0);
    rt.try_click("onboarding-add-gmail").unwrap();
    assert!(rt.find("add-account-modal").is_some());

    // First attempt: user cancels ASWebAuthenticationSession.
    rt.try_click("add-account-submit").unwrap();
    assert_eq!(launched_auth.lock().unwrap().len(), 1);
    let (auth_url_1, scheme_1) = launched_auth.lock().unwrap()[0].clone();
    assert_eq!(scheme_1, "com.googleusercontent.apps.ios-app-1");
    assert!(auth_url_1.contains("com.googleusercontent.apps.ios-app-1%3A%2Foauthredirect"));
    assert!(rt.state.add_account.busy);

    rt.state
        .complete_external_gmail_oauth(Err("Google sign-in was cancelled."));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.add_account.busy);
    assert!(rt.state.add_account.open);
    assert!(rt.find("add-account-error").is_some());

    // Second attempt: user signs in and callback URL completes exchange without client_secret.
    rt.try_click("add-account-submit").unwrap();
    assert_eq!(launched_auth.lock().unwrap().len(), 2);
    let (auth_url_2, _) = launched_auth.lock().unwrap()[1].clone();
    let parsed = url::Url::parse(&auth_url_2).unwrap();
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    let state = params.get("state").unwrap().clone();

    let cb = format!(
        "com.googleusercontent.apps.ios-app-1:/oauthredirect?code=ios-code-77&state={state}"
    );
    assert!(rt.state.complete_external_gmail_oauth(Ok(&cb)));
    rt.state.poll_pending_account_tasks();
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.add_account.open);
    assert_eq!(rt.state.accounts.len(), 1);
    assert_eq!(rt.state.accounts[0].email, "ios.grace@gmail.com");
    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);
    assert!(
        cred_store
            .read(&account_service_name("gmail:ios.grace@gmail.com"))
            .unwrap()
            .is_some()
    );

    let bodies = captured_token_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(!bodies[0].contains("client_secret"));
}

#[test]
fn mobile_revoked_gmail_banner_one_tap_reauth_at_iphone_dimensions() {
    use std::sync::Mutex;

    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );

    let base_url = rt_tokio.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let line = req.lines().next().unwrap_or("");
                    let body = if line.starts_with("POST /token") {
                        serde_json::json!({
                            "access_token": "reauth-at",
                            "refresh_token": "reauth-rt",
                            "expires_in": 3600
                        })
                        .to_string()
                    } else if line.starts_with("GET /gmail/v1/users/me/profile") {
                        serde_json::json!({ "emailAddress": "grace@gmail.com" }).to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        format!("http://{addr}")
    });

    let tmp = TempAppDir::new("mobile-gmail-reauth");
    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.ios-reauth")
            .unwrap()
            .with_base_url(&base_url);
    let mgr = AccountManager::new(&tmp.dir, cred_store.clone(), store.clone())
        .unwrap()
        .with_google_client(client.clone());
    let rec = mgr
        .upsert_gmail_tokens(
            "grace@gmail.com",
            OAuthTokenSet {
                access_token: "old-at".to_string(),
                refresh_token: "revoked-rt".to_string(),
                expires_at: 1_000,
            },
        )
        .unwrap();

    let launched_auth: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let launched_auth_c = Arc::clone(&launched_auth);

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let cred_init = cred_store.clone();
    let mgr_init = mgr.clone();
    let rt_init = Arc::clone(&rt_tokio);

    let mut rt = App::new(app_spec(placeholder_init))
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
            .with_credential_store(cred_init)
            .with_account_manager(mgr_init)
            .with_google_client(client)
            .with_sync_runtime(rt_init)
            .with_external_oauth_starter(Arc::new(move |auth_url, scheme| {
                launched_auth_c
                    .lock()
                    .unwrap()
                    .push((auth_url.to_string(), scheme.to_string()));
                Ok(())
            }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Simulate SyncEngine reporting Sign-in required (invalid_grant).
    rt.state.set_sync_status(
        &rec.id,
        normie_sync::sync_engine::AccountSyncStatus::Error(
            "Sign-in required: Token has been expired or revoked.".to_string(),
        ),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.accounts[0].status, AccountStatus::NeedsSignIn);
    let retry_key = format!("retry-sign-in-{}", rec.id);
    let (retry_rect, _) = rt
        .presented(&retry_key)
        .expect("mobile needs-sign-in retry button");
    assert!(
        retry_rect[3] >= 44.0,
        "mobile retry button height {} < 44pt",
        retry_rect[3]
    );
    assert!(
        retry_rect[1] + retry_rect[3] <= 852.0 - safe_area[2],
        "mobile retry button overlaps bottom safe area"
    );
    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings: {warnings:?}"
    );

    // One-tap reconnect directly launches external OAuth with login_hint.
    rt.try_click(&retry_key).unwrap();
    let (auth_url, _) = launched_auth.lock().unwrap()[0].clone();
    let parsed = url::Url::parse(&auth_url).unwrap();
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("login_hint").map(String::as_str),
        Some("grace@gmail.com")
    );
    let state = params.get("state").unwrap().clone();
    let cb = format!(
        "com.googleusercontent.apps.ios-reauth:/oauthredirect?code=reauth-ok&state={state}"
    );
    assert!(rt.state.complete_external_gmail_oauth(Ok(&cb)));
    rt.state.poll_pending_account_tasks();
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);
    assert!(rt.find("needs-sign-in-banner").is_none());
}
