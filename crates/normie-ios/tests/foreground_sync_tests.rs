use normie_app::app::NormieApp;
use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::AccountStatus;
use normie_core::safe_storage::{accounts_file_path, read_accounts_file};
use normie_ios::{IosBootstrapConfig, bootstrap_app_with_controller};
use normie_sync::accounts::{AccountSetupError, AccountVerifier, PasswordAccountSettings};
use normie_sync::imap_provider::{ImapAuth, ImapConfig, ImapProvider};
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::provider::AsyncMailProvider;
use normie_sync::smtp::{BuiltMessage, SmtpError, SmtpSender};
use rune::{Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempIosDir {
    dir: PathBuf,
}

impl TempIosDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }
}

impl Drop for TempIosDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct MockImapOnlyVerifier;

#[async_trait::async_trait]
impl AccountVerifier for MockImapOnlyVerifier {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError> {
        let mut imap = ImapProvider::new(ImapConfig {
            host: settings.imap.host.clone(),
            port: settings.imap.port,
            security: settings.imap.security.into(),
            user: settings.user.clone(),
            auth: ImapAuth::Password(password.to_string()),
            saves_sent: settings.saves_sent,
            tls_config: None,
            idle_timeout: Duration::from_secs(10),
        });
        imap.connect()
            .await
            .map_err(|e| AccountSetupError::Verify(e.to_string()))?;
        let _ = imap.close().await;
        Ok(())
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

fn clear_and_type(rt: &mut rune::Runtime<NormieApp>, key: &str, value: &str) {
    rt.try_click(key).unwrap();
    for _ in 0..16 {
        rt.key(KeyEvent {
            key: Key::Backspace,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    send_text(rt, value);
}

fn wait_until(
    rt: &mut rune::Runtime<NormieApp>,
    timeout: Duration,
    mut pred: impl FnMut(&NormieApp) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        rt.frame(1.0 / 60.0);
        if pred(&rt.state) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn real_mode_onboards_generic_imap_syncs_live_idle_pauses_on_background_and_shows_offline() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::generic_imap();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let msg1 = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nSubject: Initial Sync Msg\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <m1@example.com>\r\n\r\nHello 1\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", msg1, vec![], vec![], None, now_ms()));

    let tmp = TempIosDir::new("normie-ios-fg-sync");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store.clone())
        .with_account_verifier(Arc::new(MockImapOnlyVerifier))
        .with_sync_runtime(sync_rt.clone());

    let (app, controller) = bootstrap_app_with_controller(cfg).expect("bootstrap real iOS app");
    assert!(tmp.dir.join("normie.sqlite").is_file());
    assert!(!tmp.dir.join("normie-fake.sqlite").exists());

    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Empty real inbox offers >= 44pt onboarding CTAs for iCloud and IMAP/SMTP.
    assert!(rt.state.accounts.is_empty());
    assert!(rt.find("onboarding-add-icloud").is_some());
    assert!(rt.find("onboarding-add-imap").is_some());
    let (icloud_btn_rect, _) = rt.presented("onboarding-add-icloud").unwrap();
    assert!(
        icloud_btn_rect[3] >= 44.0,
        "onboarding iCloud button height {} < 44pt",
        icloud_btn_rect[3]
    );

    // Open Add Account modal for IMAP/SMTP with simulated iOS soft keyboard inset.
    rt.try_click("onboarding-add-imap").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("add-account-modal").is_some());

    // Submit button must remain above the keyboard inset and >= 44pt tall.
    let (submit_rect, _) = rt.presented("add-account-submit").unwrap();
    assert!(
        submit_rect[3] >= 44.0,
        "submit button height {} < 44pt",
        submit_rect[3]
    );
    assert!(
        submit_rect[1] + submit_rect[3] <= 852.0 - 310.0,
        "submit button bottom {} obscured by keyboard inset 310",
        submit_rect[1] + submit_rect[3]
    );

    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "imap-pass-123");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());

    // Scroll the modal body above the 310pt soft keyboard to reach security & SMTP fields.
    let (body_rect, _) = rt.presented("add-account-body").unwrap();
    let scroll_x = body_rect[0] + body_rect[2] * 0.5;
    let scroll_y = body_rect[1] + body_rect[3] * 0.5;
    rt.wheel(scroll_x, scroll_y, 280.0);
    rt.frame(1.0 / 60.0);
    if rt.try_click("add-account-imap-sec-none").is_err() {
        rt.wheel(scroll_x, scroll_y, -560.0);
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-imap-sec-none").unwrap();
    }
    clear_and_type(&mut rt, "add-account-smtp-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-smtp-port", "2525");
    if rt.try_click("add-account-smtp-sec-none").is_err() {
        rt.wheel(scroll_x, scroll_y, -200.0);
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-smtp-sec-none").unwrap();
    }

    // Submit remains visible above the keyboard after scrolling.
    let (submit_after_scroll, _) = rt.presented("add-account-submit").unwrap();
    assert!(
        submit_after_scroll[1] + submit_after_scroll[3] <= 852.0 - 310.0,
        "submit button obscured by keyboard after scroll"
    );
    rt.try_click("add-account-submit").unwrap();

    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && !s.accounts.is_empty()
    }));
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    let acct_id = "imap:ada@example.com@127.0.0.1";
    assert_eq!(rt.state.accounts[0].id, acct_id);
    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);
    assert!(
        cred_store
            .read(&account_service_name(acct_id))
            .unwrap()
            .is_some()
    );
    assert_eq!(
        read_accounts_file(&accounts_file_path(&tmp.dir))
            .unwrap()
            .len(),
        1
    );

    // Initial sync brings msg1 into Unified Inbox.
    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            s.rows.iter().any(|r| r.subject == "Initial Sync Msg")
        }),
        "expected Initial Sync Msg to sync into Unified Inbox"
    );

    // Wait for IDLE to be entered on MockImapServer, then push msg2 live over IDLE.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cmds = sync_rt.block_on(imap.recorded_commands());
        if cmds.iter().any(|c| c.contains("IDLE")) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for IDLE");
        std::thread::sleep(Duration::from_millis(20));
    }

    let msg2 = b"From: Lin <lin@example.com>\r\nTo: ada@example.com\r\nSubject: Live IDLE Msg\r\nDate: Tue, 08 Dec 2026 12:05:00 +0000\r\nMessage-ID: <m2@example.com>\r\n\r\nHello 2\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", msg2, vec![], vec![], None, now_ms() + 1000));

    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            s.rows.iter().any(|r| r.subject == "Live IDLE Msg")
        }),
        "expected Live IDLE Msg via live IDLE push"
    );

    // Backgrounding pauses IDLE cleanly (sends DONE and stops sync handles).
    controller.pause_foreground_sync();
    assert!(controller.is_paused());
    assert_eq!(controller.active_sync_count(), 0);
    let cmds_after_pause = sync_rt.block_on(imap.recorded_commands());
    assert!(
        cmds_after_pause.iter().any(|c| c == "DONE"),
        "expected DONE command on IDLE pause, got {cmds_after_pause:?}"
    );

    // Message delivered while backgrounded does not sync while paused.
    let msg3 = b"From: Ada <ada2@example.com>\r\nTo: ada@example.com\r\nSubject: Background Delta Msg\r\nDate: Tue, 08 Dec 2026 12:10:00 +0000\r\nMessage-ID: <m3@example.com>\r\n\r\nHello 3\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", msg3, vec![], vec![], None, now_ms() + 2000));
    std::thread::sleep(Duration::from_millis(150));
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.state
            .rows
            .iter()
            .any(|r| r.subject == "Background Delta Msg"),
        "must not sync while paused in background"
    );

    // Resuming foreground restarts live sync and fetches msg3 via CONDSTORE delta.
    controller.resume_foreground_sync();
    assert!(!controller.is_paused());
    assert_eq!(controller.active_sync_count(), 1);
    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            s.rows.iter().any(|r| r.subject == "Background Delta Msg")
        }),
        "expected Background Delta Msg after foreground resume"
    );

    // Offline status indicator transitions cleanly.
    controller.set_network_offline(true);
    assert!(wait_until(&mut rt, Duration::from_secs(2), |s| {
        s.network_offline
    }));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("Sync status: Offline"),
        "expected Sync status: Offline in accessibility tree"
    );
    controller.set_network_offline(false);
    assert!(wait_until(&mut rt, Duration::from_secs(2), |s| {
        !s.network_offline
    }));

    controller.pause_foreground_sync();
}

struct IcloudRedirectVerifier {
    mock_port: u16,
}

#[async_trait::async_trait]
impl AccountVerifier for IcloudRedirectVerifier {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError> {
        // Confirm validate_password_account resolved iCloud defaults, then verify against local MockImapServer.
        assert_eq!(settings.imap.host, "imap.mail.me.com");
        assert_eq!(settings.imap.port, 993);
        assert_eq!(settings.smtp.host, "smtp.mail.me.com");
        assert_eq!(settings.smtp.port, 587);
        let mut imap = ImapProvider::new(ImapConfig {
            host: "127.0.0.1".to_string(),
            port: self.mock_port,
            security: normie_sync::imap_provider::ImapSecurity::Plaintext,
            user: settings.user.clone(),
            auth: ImapAuth::Password(password.to_string()),
            saves_sent: settings.saves_sent,
            tls_config: None,
            idle_timeout: Duration::from_secs(10),
        });
        imap.connect()
            .await
            .map_err(|e| AccountSetupError::Verify(e.to_string()))?;
        let _ = imap.close().await;
        Ok(())
    }
}

#[test]
fn real_mode_onboards_icloud_account_and_persists_credential_under_settings_ui() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("grace@icloud.com".to_string());
    imap_state.expected_password = Some("abcd-efgh-ijkl-mnop".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let tmp = TempIosDir::new("normie-ios-icloud");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store.clone())
        .with_account_verifier(Arc::new(IcloudRedirectVerifier {
            mock_port: imap.port(),
        }))
        .with_sync_runtime(sync_rt);

    let (app, controller) = bootstrap_app_with_controller(cfg).expect("bootstrap real iOS app");
    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Enter via Settings -> Accounts -> Add iCloud Account
    rt.try_click("settings-open-btn").unwrap();
    rt.try_click("settings-tab-accounts").unwrap();
    rt.try_click("settings-add-icloud").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    clear_and_type(&mut rt, "add-account-email", "grace@icloud.com");
    clear_and_type(&mut rt, "add-account-password", "abcd-efgh-ijkl-mnop");
    rt.try_click("add-account-submit").unwrap();

    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && !s.accounts.is_empty()
    }));
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    let acct_id = "icloud:grace@icloud.com@imap.mail.me.com";
    assert_eq!(rt.state.accounts[0].id, acct_id);
    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);
    assert!(rt.find(&format!("settings-account-{acct_id}")).is_some());
    let stored = cred_store
        .read(&account_service_name(acct_id))
        .unwrap()
        .expect("iCloud credential stored");
    assert_eq!(stored.account, acct_id);

    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings in iCloud onboarding UI: {warnings:?}"
    );

    controller.pause_foreground_sync();
}

#[test]
fn backgrounding_flushes_dirty_composer_draft_and_syncs_to_server_drafts() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let tmp = TempIosDir::new("normie-ios-draft-bg");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store)
        .with_account_verifier(Arc::new(MockImapOnlyVerifier))
        .with_sync_runtime(sync_rt.clone());

    let (app, controller) = bootstrap_app_with_controller(cfg).expect("bootstrap real iOS app");
    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Onboard generic IMAP account.
    rt.try_click("onboarding-add-imap").unwrap();
    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "imap-pass-123");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
    let (body_rect, _) = rt.presented("add-account-body").unwrap();
    rt.wheel(
        body_rect[0] + body_rect[2] * 0.5,
        body_rect[1] + body_rect[3] * 0.5,
        280.0,
    );
    rt.frame(1.0 / 60.0);
    if rt.try_click("add-account-imap-sec-none").is_err() {
        rt.wheel(
            body_rect[0] + body_rect[2] * 0.5,
            body_rect[1] + body_rect[3] * 0.5,
            -560.0,
        );
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-imap-sec-none").unwrap();
    }
    clear_and_type(&mut rt, "add-account-smtp-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-smtp-port", "2525");
    if rt.try_click("add-account-smtp-sec-none").is_err() {
        rt.wheel(
            body_rect[0] + body_rect[2] * 0.5,
            body_rect[1] + body_rect[3] * 0.5,
            -200.0,
        );
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-smtp-sec-none").unwrap();
    }
    rt.try_click("add-account-submit").unwrap();
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && !s.accounts.is_empty()
    }));

    // Wait for initial sync to finish and enter IDLE (mailboxes discovered).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cmds = sync_rt.block_on(imap.recorded_commands());
        if cmds.iter().any(|c| c.contains("IDLE")) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for IDLE");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Open Composer and type a draft WITHOUT waiting for the 800ms debounce.
    rt.try_click("tool-compose-btn").unwrap();
    clear_and_type(&mut rt, "composer-to", "grace@example.com");
    clear_and_type(&mut rt, "composer-subject", "Suspended Draft");
    clear_and_type(&mut rt, "composer-body", "Persist on pause");
    assert!(rt.state.store.list_drafts().unwrap().is_empty());

    // Simulate iOS background entry: flush_composer_draft via on_rest + pause_foreground_sync.
    let _ = rt.update_if(normie_app::app::on_rest);
    controller.pause_foreground_sync();
    rt.frame(1.0 / 60.0);

    let drafts = rt.state.store.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].subject, "Suspended Draft");

    // Draft should have been synced to the server Drafts mailbox before IDLE stopped.
    let cmds = sync_rt.block_on(imap.recorded_commands());
    assert!(
        cmds.iter()
            .any(|c| c.contains("APPEND") && c.contains("Drafts")),
        "expected APPEND to Drafts on background pause, got {cmds:?}"
    );
}

#[derive(Default)]
struct RecordingSmtpSender {
    sent: std::sync::Mutex<Vec<BuiltMessage>>,
}

#[async_trait::async_trait]
impl SmtpSender for RecordingSmtpSender {
    async fn send(&self, message: &BuiltMessage) -> Result<(), SmtpError> {
        self.sent.lock().unwrap().push(message.clone());
        Ok(())
    }
}

#[test]
fn undo_send_survives_backgrounding_with_begin_background_task_and_delivers_markdown_html() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let tmp = TempIosDir::new("normie-ios-undo-bg");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let bg_events: Arc<std::sync::Mutex<Vec<bool>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let bg_events_cb = Arc::clone(&bg_events);

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store)
        .with_account_verifier(Arc::new(MockImapOnlyVerifier))
        .with_sync_runtime(sync_rt.clone())
        .with_outbox_bg_task_handler(Arc::new(move |active| {
            bg_events_cb.lock().unwrap().push(active);
        }));

    let (app, controller) = bootstrap_app_with_controller(cfg).expect("bootstrap real iOS app");
    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Onboard IMAP account.
    rt.try_click("onboarding-add-imap").unwrap();
    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "imap-pass-123");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
    let (body_rect, _) = rt.presented("add-account-body").unwrap();
    rt.wheel(
        body_rect[0] + body_rect[2] * 0.5,
        body_rect[1] + body_rect[3] * 0.5,
        280.0,
    );
    rt.frame(1.0 / 60.0);
    if rt.try_click("add-account-imap-sec-none").is_err() {
        rt.wheel(
            body_rect[0] + body_rect[2] * 0.5,
            body_rect[1] + body_rect[3] * 0.5,
            -560.0,
        );
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-imap-sec-none").unwrap();
    }
    clear_and_type(&mut rt, "add-account-smtp-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-smtp-port", "2525");
    if rt.try_click("add-account-smtp-sec-none").is_err() {
        rt.wheel(
            body_rect[0] + body_rect[2] * 0.5,
            body_rect[1] + body_rect[3] * 0.5,
            -200.0,
        );
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-smtp-sec-none").unwrap();
    }
    rt.try_click("add-account-submit").unwrap();
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && !s.accounts.is_empty()
    }));

    let acct_id = "imap:ada@example.com@127.0.0.1";
    let smtp = Arc::new(RecordingSmtpSender::default());
    controller
        .smtp_router()
        .expect("smtp_router")
        .insert(acct_id, Arc::clone(&smtp) as Arc<dyn SmtpSender>);

    // 1. Compose and Send, then Undo -> bg task turns true then false, nothing delivered.
    rt.try_click("tool-compose-btn").unwrap();
    clear_and_type(&mut rt, "composer-to", "grace@example.com");
    clear_and_type(&mut rt, "composer-subject", "Cancel Me");
    clear_and_type(&mut rt, "composer-body", "Will undo");
    rt.try_click("composer-send-btn").unwrap();
    assert_eq!(bg_events.lock().unwrap().last().copied(), Some(true));
    assert_eq!(rt.state.outbox_items.len(), 1);
    assert_eq!(
        rt.state.outbox_items[0].send_at - rt.state.outbox_items[0].created_at,
        5_000
    );

    rt.try_click("outbox-undo-btn").unwrap();
    assert_eq!(bg_events.lock().unwrap().last().copied(), Some(false));
    assert!(rt.state.store.list_outbox().unwrap().is_empty());
    assert!(smtp.sent.lock().unwrap().is_empty());

    // 2. Tap Send again and immediately enter background (pause_foreground_sync).
    // Speed up hold window slightly after verifying the 5s default above.
    rt.state.undo_send_ms = 600;
    rt.try_click("composer-body").unwrap();
    clear_and_type(&mut rt, "composer-body", "Hello **Background**");
    rt.try_click("composer-send-btn").unwrap();
    assert_eq!(bg_events.lock().unwrap().last().copied(), Some(true));

    controller.pause_foreground_sync();
    rt.frame(1.0 / 60.0);
    assert!(controller.is_paused());
    assert_eq!(controller.active_sync_count(), 0);
    assert_eq!(
        bg_events.lock().unwrap().last().copied(),
        Some(true),
        "beginBackgroundTask must remain active while Undo Send Outbox is in flight"
    );
    assert!(
        smtp.sent.lock().unwrap().is_empty(),
        "must not deliver before Undo Send window elapses"
    );

    // Wait while still paused in background: Outbox delivers Markdown->HTML and ends background task.
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if !smtp.sent.lock().unwrap().is_empty()
            && bg_events.lock().unwrap().last().copied() == Some(false)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for background Outbox delivery (sent={}, bg_events={:?})",
            smtp.sent.lock().unwrap().len(),
            bg_events.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let sent = smtp.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let raw_str = String::from_utf8_lossy(&sent[0].raw).replace("=\r\n", "");
    assert!(
        raw_str.contains("<strong>Background</strong>"),
        "expected Markdown -> HTML <strong>Background</strong> in MIME, got:\n{raw_str}"
    );
    assert!(rt.state.store.list_outbox().unwrap().is_empty());
    drop(sent);

    // 3. Resume foreground, queue another Send, background, then simulate OS expirationHandler.
    controller.resume_foreground_sync();
    rt.frame(1.0 / 60.0);
    rt.state.undo_send_ms = 5_000;
    rt.try_click("tool-compose-btn").unwrap();
    clear_and_type(&mut rt, "composer-to", "grace@example.com");
    clear_and_type(&mut rt, "composer-subject", "Expire Test");
    clear_and_type(&mut rt, "composer-body", "Queued on expire");
    rt.try_click("composer-send-btn").unwrap();
    controller.pause_foreground_sync();
    controller.handle_outbox_background_task_expired();
    assert_eq!(rt.state.store.list_outbox().unwrap().len(), 1);
}
