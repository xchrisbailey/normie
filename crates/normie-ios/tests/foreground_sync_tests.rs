use normie_app::app::NormieApp;
use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::current_epoch_ms as now_ms;
use normie_core::domain::{AccountStatus, Address, OutgoingMessage};
use normie_core::safe_storage::{
    AccountSecretPayload, accounts_file_path, parse_account_secret, read_accounts_file,
};
use normie_core::store::Store;
use normie_ios::{IosBootstrapConfig, bootstrap_app_with_controller};
use normie_sync::accounts::{AccountSetupError, AccountVerifier, PasswordAccountSettings};
use normie_sync::imap_provider::{ImapAuth, ImapConfig, ImapProvider};
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
use normie_sync::oauth::GoogleClientConfig;
use normie_sync::provider::AsyncMailProvider;
use normie_sync::smtp::{BuiltMessage, SmtpError, SmtpSender};
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{Env, Key, KeyEvent, Mods, TouchPhase};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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
    if rt.try_click(key).is_err() {
        if let Some((body_rect, _)) = rt.presented("add-account-body") {
            let cx = body_rect[0] + body_rect[2] * 0.5;
            let cy = body_rect[1] + body_rect[3] * 0.5;
            rt.wheel(cx, cy, -360.0);
            rt.frame(1.0 / 60.0);
        }
        rt.try_click(key).unwrap();
    }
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

fn swipe_touch(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    for step in 1..=4 {
        let frac = step as f32 / 4.0;
        let x = start.0 + (end.0 - start.0) * frac;
        let y = start.1 + (end.1 - start.1) * frac;
        rt.touch(id, TouchPhase::Moved, x, y, t0 + 0.02 * f64::from(step));
        rt.frame(1.0 / 60.0);
    }
    rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.12);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn mobile_swipe_triage_replays_done_undo_snooze_and_read_to_mock_imap() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let msg_done = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nSubject: Swipe Done Msg\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <swipe-done@example.com>\r\n\r\nBody 1\r\n".to_vec();
    let msg_snooze = b"From: Lin <lin@example.com>\r\nTo: ada@example.com\r\nSubject: Swipe Snooze Msg\r\nDate: Tue, 08 Dec 2026 12:05:00 +0000\r\nMessage-ID: <swipe-snooze@example.com>\r\n\r\nBody 2\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", msg_done, vec![], vec![], None, now_ms()));
    sync_rt.block_on(imap.deliver_message(
        "INBOX",
        msg_snooze,
        vec![],
        vec![],
        None,
        now_ms() + 1000,
    ));

    let tmp = TempIosDir::new("normie-ios-swipe-replay");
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

    // Onboard generic IMAP pointing at MockImapServer.
    rt.try_click("onboarding-add-imap").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "imap-pass-123");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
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
    rt.try_click("add-account-submit").unwrap();

    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open
            && s.rows.iter().any(|r| r.subject == "Swipe Done Msg")
            && s.rows.iter().any(|r| r.subject == "Swipe Snooze Msg")
    }));
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Swipe right on "Swipe Done Msg" -> optimistic removal + IMAP Archive replay.
    let done_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.subject == "Swipe Done Msg")
        .unwrap()
        .clone();
    let done_inner = format!("inner-{}-{}", done_row.account_id, done_row.thread_key);
    let (done_rect, _) = rt.presented(&done_inner).unwrap();
    let done_y = done_rect[1] + done_rect[3] * 0.5;
    swipe_touch(&mut rt, 1, (40.0, done_y), (220.0, done_y), 0.1);
    assert!(!rt.state.rows.iter().any(|r| r.key == done_row.key));

    let replay_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.frame(1.0 / 60.0);
        let inbox_msgs = sync_rt.block_on(imap.mailbox_messages("INBOX"));
        let archive_msgs = sync_rt.block_on(imap.mailbox_messages("Archive"));
        if inbox_msgs.len() == 1 && archive_msgs.len() == 1 {
            break;
        }
        assert!(
            Instant::now() < replay_deadline,
            "timed out waiting for Done replay to MockImapServer (inbox={}, archive={})",
            inbox_msgs.len(),
            archive_msgs.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 2. Tap Undo toast -> restores in UI and replays back into INBOX on MockImapServer.
    let undo_id = rt.state.toasts.last().expect("Done undo toast").id;
    rt.try_click(&format!("toast-undo-{undo_id}")).unwrap();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.rows.iter().any(|r| r.key == done_row.key));

    let undo_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.frame(1.0 / 60.0);
        let inbox_msgs = sync_rt.block_on(imap.mailbox_messages("INBOX"));
        let archive_msgs = sync_rt.block_on(imap.mailbox_messages("Archive"));
        if inbox_msgs.len() == 2 && archive_msgs.is_empty() {
            break;
        }
        assert!(
            Instant::now() < undo_deadline,
            "timed out waiting for Undo replay to MockImapServer (inbox={}, archive={})",
            inbox_msgs.len(),
            archive_msgs.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 3. Swipe left on "Swipe Snooze Msg" -> tap Snooze -> pick preset -> replays to Snoozed mailbox.
    let snooze_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.subject == "Swipe Snooze Msg")
        .unwrap()
        .clone();
    let snooze_inner = format!("inner-{}-{}", snooze_row.account_id, snooze_row.thread_key);
    let (snooze_rect, _) = rt.presented(&snooze_inner).unwrap();
    let snooze_y = snooze_rect[1] + snooze_rect[3] * 0.5;
    swipe_touch(&mut rt, 2, (320.0, snooze_y), (210.0, snooze_y), 0.5);
    rt.try_click(&format!(
        "row-snooze-{}-{}",
        snooze_row.account_id, snooze_row.thread_key
    ))
    .unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("when-picker-choice-0").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.rows.iter().any(|r| r.key == snooze_row.key));

    let snooze_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.frame(1.0 / 60.0);
        let snoozed_msgs = sync_rt.block_on(imap.mailbox_messages("Snoozed"));
        if snoozed_msgs.len() == 1 {
            break;
        }
        assert!(
            Instant::now() < snooze_deadline,
            "timed out waiting for Snooze replay to MockImapServer"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // 4. Swipe left -> More -> Mark Read on remaining message -> replays \Seen flag to MockImapServer.
    let rem_row = rt.state.rows[0].clone();
    assert!(rem_row.unread);
    let rem_inner = format!("inner-{}-{}", rem_row.account_id, rem_row.thread_key);
    let (rem_rect, _) = rt.presented(&rem_inner).unwrap();
    let rem_y = rem_rect[1] + rem_rect[3] * 0.5;
    swipe_touch(&mut rt, 3, (320.0, rem_y), (210.0, rem_y), 1.0);
    rt.try_click(&format!(
        "row-more-{}-{}",
        rem_row.account_id, rem_row.thread_key
    ))
    .unwrap();
    rt.frame(1.0 / 60.0);
    rt.try_click("swipe-more-toggle-read").unwrap();
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.rows[0].unread);

    let read_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.frame(1.0 / 60.0);
        let inbox_msgs = sync_rt.block_on(imap.mailbox_messages("INBOX"));
        if inbox_msgs
            .iter()
            .any(|m| m.flags.iter().any(|f| f == "\\Seen"))
        {
            break;
        }
        assert!(
            Instant::now() < read_deadline,
            "timed out waiting for \\Seen replay to MockImapServer"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    controller.pause_foreground_sync();
}

#[test]
fn mobile_tap_unread_thread_opens_reader_and_replays_seen_to_mock_imap() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    let msg_unread = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nSubject: Read On Open Msg\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <read-on-open@example.com>\r\n\r\nHello mobile reader\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", msg_unread, vec![], vec![], None, now_ms()));

    let tmp = TempIosDir::new("normie-ios-read-on-open");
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

    rt.try_click("onboarding-add-imap").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "imap-pass-123");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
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
    rt.try_click("add-account-submit").unwrap();

    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && s.rows.iter().any(|r| r.subject == "Read On Open Msg")
    }));
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    let row = rt.state.rows[0].clone();
    assert!(row.unread, "newly synced message must start unread");
    let row_key = format!("row-{}-{}", row.account_id, row.thread_key);
    rt.try_click(&row_key).unwrap();
    rt.frame(1.0 / 60.0);

    assert!(rt.state.reader.is_some(), "tapping row must open Reader");
    assert!(
        !rt.state.rows[0].unread,
        "opening unread Thread on iOS must mark it read locally"
    );

    let seen_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        rt.frame(1.0 / 60.0);
        let inbox_msgs = sync_rt.block_on(imap.mailbox_messages("INBOX"));
        if inbox_msgs
            .iter()
            .any(|m| m.flags.iter().any(|f| f == "\\Seen"))
        {
            break;
        }
        assert!(
            Instant::now() < seen_deadline,
            "timed out waiting for \\Seen replay to MockImapServer after opening Thread"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    controller.pause_foreground_sync();
}

#[test]
fn real_mode_onboards_gmail_public_client_and_recovers_from_revoked_token() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let captured_token_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_token_bodies_c = Arc::clone(&captured_token_bodies);
    let base_url = sync_rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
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
                            "access_token": "ios-gmail-at",
                            "refresh_token": "ios-gmail-rt",
                            "expires_in": 3600
                        })
                        .to_string()
                    } else if line.starts_with("GET /gmail/v1/users/me/profile") {
                        serde_json::json!({ "emailAddress": "ios.ada@gmail.com" }).to_string()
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

    let tmp = TempIosDir::new("normie-ios-gmail");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let google_client =
        GoogleClientConfig::from_ios_reversed_scheme("com.googleusercontent.apps.ios-test-1")
            .unwrap()
            .with_base_url(&base_url);

    let presented_oauth: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let presented_oauth_c = Arc::clone(&presented_oauth);

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store.clone())
        .with_sync_runtime(sync_rt)
        .with_google_client(google_client)
        .with_oauth_presenter(Arc::new(move |auth_url, scheme| {
            presented_oauth_c
                .lock()
                .unwrap()
                .push((auth_url.to_string(), scheme.to_string()));
            Ok(())
        }));

    let (app, controller) = bootstrap_app_with_controller(cfg).expect("bootstrap real iOS app");
    assert_eq!(
        controller.google_client().map(|c| c.client_id),
        Some("ios-test-1.apps.googleusercontent.com".to_string())
    );

    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Onboard Gmail from the empty-inbox CTA -> ASWebAuthenticationSession presenter invoked.
    rt.try_click("onboarding-add-gmail").unwrap();
    assert!(rt.find("add-account-modal").is_some());
    rt.try_click("add-account-submit").unwrap();

    let (auth_url_1, scheme_1) = presented_oauth.lock().unwrap()[0].clone();
    assert_eq!(scheme_1, "com.googleusercontent.apps.ios-test-1");
    assert!(auth_url_1.contains("com.googleusercontent.apps.ios-test-1%3A%2Foauthredirect"));
    let state_1 = query_param(&auth_url_1, "state").unwrap();

    let cb_1 = format!(
        "com.googleusercontent.apps.ios-test-1:/oauthredirect?code=code-ios-1&state={state_1}"
    );
    controller.complete_gmail_oauth(Ok(&cb_1));
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && s.accounts.len() == 1
    }));

    let acct_id = "gmail:ios.ada@gmail.com";
    assert_eq!(rt.state.accounts[0].id, acct_id);
    assert_eq!(rt.state.accounts[0].status, AccountStatus::Connected);

    let stored = cred_store
        .read(&account_service_name(acct_id))
        .unwrap()
        .expect("Gmail tokens stored in CredentialStore");
    assert!(matches!(
        parse_account_secret(stored.secret()).unwrap(),
        AccountSecretPayload::OAuthTokenSet { .. }
    ));

    // Confirm public client omitted client_secret on token exchange.
    let bodies = captured_token_bodies.lock().unwrap();
    assert!(!bodies.is_empty());
    assert!(!bodies[0].contains("client_secret"));
    drop(bodies);

    // 2. Simulate revoked refresh token -> NeedsSignIn banner -> one-tap reconnect.
    rt.state.set_sync_status(
        acct_id,
        AccountSyncStatus::Error(
            "Sign-in required: Token has been expired or revoked.".to_string(),
        ),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.accounts[0].status, AccountStatus::NeedsSignIn);
    let retry_key = format!("retry-sign-in-{acct_id}");
    assert!(rt.find(&retry_key).is_some());

    rt.try_click(&retry_key).unwrap();
    assert_eq!(presented_oauth.lock().unwrap().len(), 2);
    let (auth_url_2, _) = presented_oauth.lock().unwrap()[1].clone();
    let state_2 = query_param(&auth_url_2, "state").unwrap();
    let cb_2 = format!(
        "com.googleusercontent.apps.ios-test-1:/oauthredirect?code=code-ios-2&state={state_2}"
    );
    controller.complete_gmail_oauth(Ok(&cb_2));
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        s.accounts[0].status == AccountStatus::Connected
    }));
    assert!(rt.find("needs-sign-in-banner").is_none());

    controller.pause_foreground_sync();
}

#[test]
fn real_mode_server_search_queries_mock_imap_and_renders_older_results() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("searcher@example.com".to_string());
    imap_state.expected_password = Some("search-pass".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    // Deliver a recent INBOX message and an older Archive message outside the 90-day initial sync window.
    let inbox_msg = b"From: Ada <ada@example.com>\r\n\
To: searcher@example.com\r\n\
Subject: Recent Inbox Msg\r\n\
Date: Tue, 08 Dec 2026 12:00:00 +0000\r\n\
Message-ID: <recent-1@example.com>\r\n\r\n\
Fresh inbox message.\r\n"
        .to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", inbox_msg, vec![], vec![], None, now_ms()));

    let old_ms = 1_735_689_600_000; // Jan 2025 (before 90-day sync window)
    let archived_msg = b"From: Katherine <katherine@example.com>\r\n\
To: searcher@example.com\r\n\
Subject: Archived Voyager Log\r\n\
Date: Wed, 01 Jan 2025 10:00:00 +0000\r\n\
Message-ID: <old-voyager@example.com>\r\n\r\n\
Contains older-voyager-needle in Archive.\r\n"
        .to_vec();
    sync_rt.block_on(imap.deliver_message(
        "Archive",
        archived_msg,
        vec!["\\Seen".to_string()],
        vec![],
        None,
        old_ms,
    ));

    let tmp = TempIosDir::new("normie-ios-server-search");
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

    // Onboard IMAP account cleanly via the UI form.
    rt.try_click("onboarding-add-imap").unwrap();
    rt.frame(1.0 / 60.0);
    clear_and_type(&mut rt, "add-account-email", "searcher@example.com");
    clear_and_type(&mut rt, "add-account-password", "search-pass");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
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
    rt.try_click("add-account-submit").unwrap();

    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && s.rows.iter().any(|r| r.subject == "Recent Inbox Msg")
    }));

    // Open mobile Search, verify archived message is NOT in local SQLite yet.
    rt.try_click("tool-search-btn").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "older-voyager-needle");
    assert!(rt.state.search.results.is_empty());

    // Tap explicit "Search server" button -> invokes AccountManager::search_server -> IMAP SEARCH.
    rt.try_click("search-server-btn").unwrap();
    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            matches!(
                s.search.server,
                normie_app::ui::search::ServerSearchState::Done { fetched: 1 }
            ) && s.search.results.len() == 1
        }),
        "expected AccountManager::search_server to fetch older archived message from MockImapServer"
    );
    assert_eq!(rt.state.search.results[0].subject, "Archived Voyager Log");

    let cmds = sync_rt.block_on(imap.recorded_commands());
    assert!(
        cmds.iter().any(|c| c.contains("SEARCH")),
        "expected IMAP SEARCH command against MockImapServer, got {cmds:?}"
    );

    controller.pause_foreground_sync();
}

fn query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split('?').nth(1)?;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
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

#[test]
fn send_later_shows_best_effort_copy_skips_bg_task_and_dispatches_due_on_resume_and_reopen() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();
    let smtp = sync_rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::PlainOrLogin {
                user: "ada@example.com".to_string(),
                password: "imap-pass-123".to_string(),
            },
        }))
        .unwrap();

    let tmp = TempIosDir::new("normie-ios-send-later");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let bg_events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let bg_events_cb = Arc::clone(&bg_events);

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(Arc::clone(&cred_store))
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

    // Onboard IMAP + MockSmtpServer account.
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
    clear_and_type(&mut rt, "add-account-smtp-port", &smtp.port().to_string());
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

    // Compose and open Send Later picker -> displays honest ADR-0002 best-effort copy.
    rt.try_click("tool-compose-btn").unwrap();
    clear_and_type(&mut rt, "composer-to", "grace@example.com");
    clear_and_type(&mut rt, "composer-subject", "Future Send Later");
    clear_and_type(&mut rt, "composer-body", "Later **world**");
    rt.try_click("composer-send-later-btn").unwrap();
    assert!(rt.find("when-picker-send-later-note").is_some());
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("Sends on next refresh or when Normie opens")
    );

    clear_and_type(&mut rt, "when-picker-input", "in 2 hours");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.when_picker.open);
    assert!(rt.state.composer.is_none());
    let outbox = rt.state.store.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert!(outbox[0].send_at - outbox[0].created_at > 60_000);
    assert!(
        !bg_events.lock().unwrap().contains(&true),
        "must NOT hold beginBackgroundTask for future Send Later items: {:?}",
        bg_events.lock().unwrap()
    );

    // Backgrounding pauses cleanly without holding beginBackgroundTask and without sending.
    controller.pause_foreground_sync();
    assert!(controller.is_paused());
    assert!(!bg_events.lock().unwrap().contains(&true));
    assert!(sync_rt.block_on(async { smtp.state().lock().await.received.is_empty() }));

    // Simulate a Send Later item whose scheduled time became due while suspended.
    let now = now_ms();
    let due_msg = OutgoingMessage {
        account_id: acct_id.to_string(),
        from: Address {
            name: Some("Ada".to_string()),
            address: "ada@example.com".to_string(),
        },
        to: vec![Address {
            name: None,
            address: "grace@example.com".to_string(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Due On Resume".to_string(),
        body: "Dispatched on resume".to_string(),
        in_reply_to: None,
        references: None,
        attachments: Vec::new(),
        remind_at: None,
    };
    rt.state
        .store
        .enqueue_outbox(
            &due_msg,
            "<due-resume@example.com>",
            now - 5_000,
            now - 3_600_000,
        )
        .unwrap();

    // Resuming foreground dispatches due Send Later promptly while keeping future item queued.
    controller.resume_foreground_sync();
    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            !s.outbox_items
                .iter()
                .any(|i| i.message.subject == "Due On Resume")
                && s.outbox_items
                    .iter()
                    .any(|i| i.message.subject == "Future Send Later")
        }),
        "expected Due On Resume to dispatch on resume_foreground_sync"
    );
    let sent_after_resume = sync_rt.block_on(async { smtp.state().lock().await.received.len() });
    assert_eq!(sent_after_resume, 1);

    // Cold open (re-bootstrap on same user_data_dir) dispatches due Send Later on app open.
    controller.pause_foreground_sync();
    drop(rt);
    drop(controller);

    {
        let db = Store::open(tmp.dir.join("normie.sqlite")).unwrap();
        let cold_msg = OutgoingMessage {
            subject: "Due On Cold Open".to_string(),
            ..due_msg
        };
        db.enqueue_outbox(
            &cold_msg,
            "<due-cold-open@example.com>",
            now - 2_000,
            now - 3_600_000,
        )
        .unwrap();
        db.close().unwrap();
    }

    let cfg2 = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store)
        .with_account_verifier(Arc::new(MockImapOnlyVerifier))
        .with_sync_runtime(sync_rt.clone());
    let (app2, controller2) = bootstrap_app_with_controller(cfg2).expect("reopen iOS app");
    let mut rt2 = app2.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt2.frame(0.0);

    assert!(
        wait_until(&mut rt2, Duration::from_secs(5), |s| {
            !s.outbox_items
                .iter()
                .any(|i| i.message.subject == "Due On Cold Open")
                && s.outbox_items.len() == 1
        }),
        "expected Due On Cold Open to dispatch on cold bootstrap_app_with_controller"
    );
    let sent_total = sync_rt.block_on(async { smtp.state().lock().await.received.len() });
    assert_eq!(sent_total, 2);

    controller2.pause_foreground_sync();
}

#[test]
fn sent_thread_reminder_from_reader_more_returns_thread_to_inbox_when_due() {
    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());

    let mut imap_state = MockImapState::gmail();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("imap-pass-123".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();

    // Deliver a sent Thread in [Gmail]/All Mail (not in Inbox).
    let sent_raw = concat!(
        "From: Ada <ada@example.com>\r\n",
        "To: Grace <grace@example.com>\r\n",
        "Subject: Sent Proposal For Reminder\r\n",
        "Date: Tue, 08 Dec 2026 12:00:00 +0000\r\n",
        "Message-ID: <sent-ios-rem@example.com>\r\n",
        "\r\n",
        "Following up on our proposal.\r\n"
    )
    .as_bytes()
    .to_vec();
    sync_rt.block_on(imap.deliver_message(
        "[Gmail]/All Mail",
        sent_raw,
        vec!["\\Seen".to_string()],
        vec!["\\Sent".to_string()],
        Some(9401),
        now_ms() - 60_000,
    ));

    let tmp = TempIosDir::new("normie-ios-sent-rem");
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

    // Wait for initial sync to store the sent Thread (it is NOT in Inbox).
    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            s.store
                .latest_sent_message_id(acct_id, "9401")
                .ok()
                .flatten()
                .is_some()
        }),
        "expected sent Thread 9401 to sync into SQLite"
    );
    assert!(!rt.state.rows.iter().any(|r| r.thread_key == "9401"));

    // Search for the sent Thread, open in Reader, and set a Reminder via Reader More.
    rt.try_click("tool-search-btn").unwrap();
    clear_and_type(&mut rt, "search-input", "Sent Proposal");
    rt.try_click(&format!("search-result-{acct_id}-9401"))
        .unwrap();
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.thread_key.as_str()),
        Some("9401")
    );

    rt.try_click("reader-more").unwrap();
    rt.try_click("reader-more-remind").unwrap();
    assert!(rt.state.when_picker.open);
    clear_and_type(&mut rt, "when-picker-input", "in 2 hours");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.when_picker.open);
    assert_eq!(rt.state.store.list_reminders().unwrap().len(), 1);

    rt.try_click("reader-back").unwrap();
    assert!(!rt.state.rows.iter().any(|r| r.thread_key == "9401"));

    // Update due_at to shortly in the future and wake live Scheduler -> Thread returns to Inbox!
    rt.state
        .store
        .upsert_reminder(acct_id, "<sent-ios-rem@example.com>", now_ms() + 150)
        .unwrap();
    if let Some(ref notifier) = rt.state.outbox_notifier {
        notifier.notify_one();
    }

    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |s| {
            s.rows
                .iter()
                .any(|r| r.thread_key == "9401" && r.tags.reminder)
        }),
        "expected due Reminder to return sent Thread 9401 to Unified Inbox and refresh UI"
    );
    assert!(
        rt.accessibility_json().to_string().contains("Reminder"),
        "expected Reminder badge in refreshed Unified Inbox"
    );

    controller.pause_foreground_sync();
}

#[test]
fn foreground_sync_and_triage_reconcile_64_cap_scheduled_notifications_through_sink() {
    use normie_app::shell::{RecordingScheduledNotificationSink, ScheduledNotificationKind};

    let sync_rt = Arc::new(normie_sync::runtime::build_default_sync_runtime().unwrap());
    let mut imap_state = MockImapState::generic_imap();
    imap_state.expected_user = Some("ada@example.com".to_string());
    imap_state.expected_password = Some("pw".to_string());
    let imap = sync_rt
        .block_on(MockImapServer::start_with_state(imap_state))
        .unwrap();
    let smtp = sync_rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::PlainOrLogin {
                user: "ada@example.com".to_string(),
                password: "pw".to_string(),
            },
        }))
        .unwrap();

    let raw_in = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nSubject: Snooze Foreground\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: <fg-snz@example.com>\r\n\r\nHello\r\n".to_vec();
    let raw_sent = b"From: Ada <ada@example.com>\r\nTo: grace@example.com\r\nSubject: Sent Foreground Reminder\r\nDate: Tue, 08 Dec 2026 12:05:00 +0000\r\nMessage-ID: <fg-rem@example.com>\r\n\r\nChecking in\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", raw_in, vec![], vec![], None, now_ms()));
    sync_rt.block_on(imap.deliver_message(
        "Sent",
        raw_sent,
        vec!["\\Seen".to_string()],
        vec![],
        None,
        now_ms(),
    ));

    let tmp = TempIosDir::new("normie-ios-fg-sched");
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let sched_sink = Arc::new(RecordingScheduledNotificationSink::default());

    let cfg = IosBootstrapConfig::new(tmp.dir.clone())
        .with_use_fake(false)
        .with_credential_store(cred_store)
        .with_account_verifier(Arc::new(MockImapOnlyVerifier))
        .with_sync_runtime(sync_rt.clone())
        .with_scheduled_notification_sink(sched_sink.clone());

    let (app, controller) = bootstrap_app_with_controller(cfg).unwrap();
    let mut rt = app.headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);

    // Add IMAP account via UI.
    rt.try_click("onboarding-add-imap").unwrap();
    clear_and_type(&mut rt, "add-account-email", "ada@example.com");
    clear_and_type(&mut rt, "add-account-password", "pw");
    clear_and_type(&mut rt, "add-account-imap-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-imap-port", &imap.port().to_string());
    clear_and_type(&mut rt, "add-account-smtp-host", "127.0.0.1");
    clear_and_type(&mut rt, "add-account-smtp-port", &smtp.port().to_string());
    if rt.state.add_account.imap_security != normie_sync::accounts::SecurityMode::None {
        rt.try_click("add-account-imap-sec-none").unwrap();
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-imap-sec-none").unwrap();
    }
    if rt.state.add_account.smtp_security != normie_sync::accounts::SecurityMode::None {
        rt.try_click("add-account-smtp-sec-none").unwrap();
        rt.frame(1.0 / 60.0);
        rt.try_click("add-account-smtp-sec-none").unwrap();
    }
    rt.try_click("add-account-submit").unwrap();
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        !s.add_account.open && !s.accounts.is_empty()
    }));

    let acct_id = "imap:ada@example.com@127.0.0.1";
    assert!(wait_until(&mut rt, Duration::from_secs(5), |s| {
        s.rows.iter().any(|r| r.subject == "Snooze Foreground")
            && s.store
                .latest_sent_message_id(acct_id, "<fg-rem@example.com>")
                .ok()
                .flatten()
                .is_some()
    }));

    let snz_key = rt
        .state
        .rows
        .iter()
        .find(|r| r.subject == "Snooze Foreground")
        .unwrap()
        .key
        .clone();
    let future_base = now_ms() + 300_000;

    assert!(rt.state.snooze_thread(&snz_key, future_base + 10_000, None));
    assert!(
        sched_sink
            .pending()
            .iter()
            .any(|n| n.kind == ScheduledNotificationKind::Snooze && n.body == "Snooze Foreground")
    );

    assert!(rt.state.set_thread_reminder(
        acct_id,
        "<fg-rem@example.com>",
        "<fg-rem@example.com>",
        future_base + 20_000,
        None,
    ));
    assert_eq!(sched_sink.pending().len(), 2);

    // Inbound reply arrives over live IDLE / sync and auto-cancels the Reminder; foreground sync
    // completion reconciles it out of scheduled pending notifications.
    let reply_raw = b"From: Grace <grace@example.com>\r\nTo: ada@example.com\r\nIn-Reply-To: <fg-rem@example.com>\r\nSubject: Re: Sent Foreground Reminder\r\nDate: Tue, 08 Dec 2026 12:10:00 +0000\r\nMessage-ID: <fg-reply@example.com>\r\n\r\nReplied!\r\n".to_vec();
    sync_rt.block_on(imap.deliver_message("INBOX", reply_raw, vec![], vec![], None, now_ms()));
    if let Some(mgr) = controller.account_manager() {
        mgr.trigger_sync_all();
    }

    assert!(
        wait_until(&mut rt, Duration::from_secs(5), |_| {
            let p = sched_sink.pending();
            p.len() == 1 && p[0].kind == ScheduledNotificationKind::Snooze
        }),
        "foreground sync after inbound reply must auto-cancel Reminder and reconcile pending notifications"
    );

    controller.pause_foreground_sync();
}
