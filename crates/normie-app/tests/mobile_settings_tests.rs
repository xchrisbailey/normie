use normie_app::app::{NormieApp, app_spec};
use normie_app::shell::{RecordingBadgeSink, RecordingNotificationSink, notify_arrived_threads};
use normie_app::ui::settings::SettingsTab;
use normie_core::config::{Appearance, ColorMode, load_settings_or_default};
use normie_core::credentials::{CredentialStore, InMemoryCredentialStore, account_service_name};
use normie_core::domain::{
    Account, AccountKind, AccountStatus, Address, DraftContent, OutgoingMessage, thread_row_key,
};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::safe_storage::{
    AccountRecord, ElectronAccountStatus, accounts_file_path, read_accounts_file,
    write_accounts_file,
};
use normie_core::splits::load_splits_file;
use normie_core::store::Store;
use normie_sync::accounts::{
    AccountManager, AccountSetupError, AccountVerifier, PasswordAccountSettings, PasswordProvider,
};
use rune::{App, Env, Key, KeyEvent, Mods};
use rusqlite::params;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
    settings_path: PathBuf,
    themes_dir: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-app-mobile-settings-{name}-{}-{id}",
            std::process::id()
        ));
        let themes_dir = dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        let db = dir.join("test.sqlite");
        let settings_path = dir.join("settings.json");
        Self {
            dir,
            db,
            settings_path,
            themes_dir,
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn assert_scroll_touch_target(rt: &rune::Runtime<NormieApp>, key: &str) {
    let (rect, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("missing presented rect for {key}"));
    assert!(
        rect[2] >= 43.9 && rect[3] >= 43.9,
        "mobile target {key} smaller than 44x44 pt: {}x{} (rect={rect:?})",
        rect[2],
        rect[3]
    );
    assert!(
        rect[0] >= -0.5 && rect[0] + rect[2] <= 393.5,
        "mobile target {key} horizontally outside 393pt viewport: {rect:?}"
    );
}

fn assert_touch_target(rt: &rune::Runtime<NormieApp>, key: &str, safe_top: f32, safe_bottom: f32) {
    assert_scroll_touch_target(rt, key);
    let (rect, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("missing presented rect for {key}"));
    assert!(
        rect[1] >= safe_top - 0.5 && rect[1] + rect[3] <= 852.0 - safe_bottom + 0.5,
        "mobile target {key} violates vertical safe area [{safe_top}..{}]: {rect:?}",
        852.0 - safe_bottom
    );
}

fn assert_no_overflow(rt: &rune::Runtime<NormieApp>, context: &str) {
    let warnings: Vec<_> = rt
        .overflow_warnings()
        .into_iter()
        .filter(|w| w.path != "root/split-measure-row")
        .collect();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings in {context}: {warnings:?}"
    );
}

#[test]
fn mobile_settings_appearance_theme_color_mode_and_reader_css_393x852() {
    let tmp = TempDir::new("appearance");
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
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
            .expect("init mobile settings NormieApp")
            .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_top = 59.0;
    let safe_bottom = 34.0;
    rt.set_safe_area([safe_top, 0.0, safe_bottom, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Open Settings -> Appearance
    rt.try_click("settings-open-btn").expect("open Settings");
    assert!(rt.state.settings_open);
    rt.try_click("settings-tab-appearance")
        .expect("open Appearance tab");
    assert_eq!(rt.state.settings_tab, SettingsTab::Appearance);

    assert_no_overflow(&rt, "mobile Settings -> Appearance");

    for key in [
        "settings-close-btn",
        "settings-tab-accounts",
        "settings-tab-splits",
        "settings-tab-appearance",
        "settings-mode-system",
        "settings-mode-light",
        "settings-mode-dark",
        "settings-scroll",
    ] {
        assert_touch_target(&rt, key, safe_top, safe_bottom);
    }
    for key in [
        "theme-tile-normie",
        "theme-tile-catppuccin",
        "theme-tile-dracula",
    ] {
        assert_scroll_touch_target(&rt, key);
    }
    for hidden_key in [
        "settings-family-geist",
        "settings-family-katagami",
        "settings-font-sans",
        "settings-size-13",
        "settings-density-compact",
        "settings-reduce-motion",
    ] {
        assert!(
            rt.find(hidden_key).is_none(),
            "desktop Appearance control {hidden_key} must be hidden on mobile"
        );
    }

    assert!(
        rt.scroll_max_f64("settings-scroll")
            .is_some_and(|(_, max_y)| max_y > 0.0),
        "mobile Settings Appearance must be vertically scrollable on 393x852"
    );

    // Select ColorMode::Light and Catppuccin theme (Latte light look)
    rt.try_click("settings-mode-light")
        .expect("select Light mode");
    rt.try_click("theme-tile-catppuccin")
        .expect("select Catppuccin theme");
    assert_eq!(rt.state.color_mode, ColorMode::Light);
    assert_eq!(rt.state.theme_id, "catppuccin");

    // Close Settings, open a Thread in Reader, verify light CSS palette
    rt.try_click("settings-close-btn").expect("close Settings");
    assert!(!rt.state.settings_open);
    let first = rt.state.rows[0].clone();
    let row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&row_key).expect("open Thread in Reader");
    rt.frame(1.0 / 60.0);
    let light_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("Reader HTML snapshot in Catppuccin Light");
    assert!(
        light_html.contains(":root { color-scheme: light; }"),
        "expected light color-scheme in Reader HTML: {light_html}"
    );
    assert!(
        light_html.contains("background: #eff1f5;"),
        "expected Catppuccin Latte ground #eff1f5 in Reader HTML"
    );

    // Back from Reader, reopen Settings, switch to Dracula + ColorMode::Dark
    rt.try_click("reader-back").expect("close Reader");
    rt.try_click("settings-open-btn").expect("reopen Settings");
    rt.try_click("settings-tab-appearance")
        .expect("open Appearance tab");
    rt.try_click("settings-mode-dark")
        .expect("select Dark mode");
    rt.try_click("theme-tile-dracula")
        .expect("select Dracula theme");
    rt.try_click("settings-close-btn").expect("close Settings");

    rt.try_click(&row_key).expect("reopen Thread in Reader");
    rt.frame(1.0 / 60.0);
    let dark_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("Reader HTML snapshot in Dracula Dark");
    assert!(
        dark_html.contains(":root { color-scheme: dark; }"),
        "expected dark color-scheme in Reader HTML"
    );
    assert_ne!(
        light_html, dark_html,
        "Reader HTML CSS must update when Theme & Color Mode change"
    );

    // Verify persistence across restart
    let persisted = load_settings_or_default(&tmp.settings_path);
    assert_eq!(persisted.theme, "dracula");
    assert_eq!(persisted.color_mode, ColorMode::Dark);

    let store2 = Store::open(&tmp.db).unwrap();
    let restarted = NormieApp::with_config(
        store2,
        Vec::new(),
        persisted.appearance,
        persisted.color_mode,
        persisted.theme,
        Some(tmp.settings_path.clone()),
        tmp.themes_dir.clone(),
    )
    .expect("rehydrate NormieApp from persisted settings");
    assert_eq!(restarted.theme_id, "dracula");
    assert_eq!(restarted.color_mode, ColorMode::Dark);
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

struct AcceptIcloudVerifier;

#[async_trait::async_trait]
impl AccountVerifier for AcceptIcloudVerifier {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError> {
        if settings.provider == PasswordProvider::Icloud && password == "app-pass-ok" {
            Ok(())
        } else {
            Err(AccountSetupError::Verify(
                "Sign-in failed: invalid app-specific password".to_string(),
            ))
        }
    }
}

fn seed_account_data(store: &Store, acct_id: &str, thread_key: &str, msg_id: &str, subject: &str) {
    store
        .with_writer_for_test({
            let acct_id = acct_id.to_string();
            let thread_key = thread_key.to_string();
            let msg_id = msg_id.to_string();
            let subject = subject.to_string();
            move |conn| {
                conn.execute(
                    "INSERT INTO mailboxes(account_id, path, role) VALUES (?1, 'INBOX', 'inbox')",
                    params![acct_id],
                )?;
                conn.execute(
                    "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                     VALUES (?1, 'INBOX', 1, 'r1', ?2, ?3, ?4, '{\"address\":\"sender@example.com\"}', '[]', 5000, '[]', '[\"\\\\Inbox\"]', 1, 1, 1)",
                    params![acct_id, thread_key, msg_id, subject],
                )?;
                let mid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO bodies(message_id, raw, text) VALUES (?1, X'41', 'hello body')",
                    params![mid],
                )?;
                conn.execute(
                    "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                     VALUES (?1, ?2, ?3, 'Sender', 5000, 'hello body', 1, 1, 1)",
                    params![acct_id, thread_key, subject],
                )?;
                let snooze_key = format!("{thread_key}-snoozed");
                conn.execute(
                    "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                     VALUES (?1, ?2, 'Snoozed', 'Sender', 4000, 'later', 0, 1, 0)",
                    params![acct_id, snooze_key],
                )?;
                conn.execute(
                    "INSERT INTO pending_changes(account_id, thread_key, mailbox, uids_json, edit_json, created_at)
                     VALUES (?1, ?2, 'INBOX', '[1]', '{}', 1000)",
                    params![acct_id, thread_key],
                )?;
                conn.execute(
                    "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, ?2)",
                    params![acct_id, thread_key],
                )?;
                let out_msg = serde_json::to_string(&OutgoingMessage {
                    account_id: acct_id.clone(),
                    from: Address {
                        name: None,
                        address: "a@b.com".to_string(),
                    },
                    to: vec![Address {
                        name: None,
                        address: "c@d.com".to_string(),
                    }],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: "Out".to_string(),
                    body: "hi".to_string(),
                    in_reply_to: None,
                    references: None,
                    attachments: Vec::new(),
                    remind_at: None,
                })
                .unwrap();
                let draft_msg = serde_json::to_string(&DraftContent {
                    account_id: acct_id.clone(),
                    from: None,
                    to: String::new(),
                    cc: String::new(),
                    bcc: String::new(),
                    subject: "Draft".to_string(),
                    body: "hi".to_string(),
                    in_reply_to: None,
                    references: None,
                    attachments: Vec::new(),
                })
                .unwrap();
                conn.execute(
                    "INSERT INTO outbox(account_id, message_id, message_json, send_at, created_at)
                     VALUES (?1, ?2, ?3, 9000000000000, 1000)",
                    params![acct_id, msg_id, out_msg],
                )?;
                conn.execute(
                    "INSERT INTO drafts(account_id, content_json, updated_at)
                     VALUES (?1, ?2, 1000)",
                    params![acct_id, draft_msg],
                )?;
                conn.execute(
                    "INSERT INTO draft_deletions(account_id, mailbox, uid) VALUES (?1, 'Drafts', 1)",
                    params![acct_id],
                )?;
                conn.execute(
                    "INSERT INTO thread_refs(account_id, message_id, thread_key) VALUES (?1, ?2, ?3)",
                    params![acct_id, msg_id, thread_key],
                )?;
                conn.execute(
                    "INSERT INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                     VALUES (?1, ?2, 9000000000000, '[]')",
                    params![acct_id, snooze_key],
                )?;
                conn.execute(
                    "INSERT INTO reminders(account_id, message_id, due_at) VALUES (?1, ?2, 9000000000000)",
                    params![acct_id, msg_id],
                )?;
                Ok(())
            }
        })
        .unwrap();
}

#[test]
fn mobile_settings_accounts_add_reauth_and_remove_cleans_sqlite_json_keychain_and_badge_393x852() {
    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );

    let tmp = TempDir::new("accounts");
    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let badge_sink = Arc::new(RecordingBadgeSink::default());

    let keep_id = "gmail:keep@gmail.com";
    let victim_id = "icloud:victim@icloud.com@imap.mail.me.com";
    let accounts_path = accounts_file_path(&tmp.dir);
    write_accounts_file(
        &accounts_path,
        &[AccountRecord {
            id: keep_id.to_string(),
            kind: AccountKind::Gmail,
            email: "keep@gmail.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        }],
    )
    .unwrap();
    cred_store
        .write(
            &account_service_name(keep_id),
            keep_id,
            br#"{"refreshToken":"rt-keep"}"#,
        )
        .unwrap();
    store
        .upsert_account(keep_id, AccountKind::Gmail, "keep@gmail.com")
        .unwrap();
    store
        .set_identities(keep_id, &["keep@gmail.com".to_string()])
        .unwrap();
    seed_account_data(&store, keep_id, "t-keep", "<keep@gmail.com>", "Keep Thread");

    let mgr = AccountManager::new(&tmp.dir, cred_store.clone(), store.clone()).unwrap();
    let store_check = store.clone();
    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();
    let badge_init = Arc::clone(&badge_sink) as Arc<dyn normie_app::shell::BadgeSink>;
    let cred_init = Arc::clone(&cred_store);

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .with_account_manager(mgr)
            .with_account_verifier(Arc::new(AcceptIcloudVerifier))
            .with_sync_runtime(Arc::clone(&rt_tokio))
            .with_badge_sink(badge_init)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_top = 59.0;
    let safe_bottom = 34.0;
    rt.set_safe_area([safe_top, 0.0, safe_bottom, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.unread_badge_count(), 1);
    assert_eq!(badge_sink.latest(), Some(1));

    // 1. Open Settings -> Accounts and add an iCloud account on 393x852 with keyboard inset
    rt.try_click("settings-open-btn").expect("open Settings");
    rt.try_click("settings-tab-accounts")
        .expect("open Accounts tab");
    assert_no_overflow(&rt, "mobile Settings -> Accounts initial");
    for key in [
        "settings-add-icloud",
        "settings-add-imap",
        "settings-add-gmail",
        &format!("settings-account-remove-{keep_id}"),
    ] {
        assert_scroll_touch_target(&rt, key);
    }
    assert!(
        rt.find(&format!("account-identities-btn-{keep_id}"))
            .is_none(),
        "desktop Identities editor button must be hidden on mobile"
    );

    rt.try_click("settings-add-icloud")
        .expect("open Add iCloud Account");
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    assert_no_overflow(&rt, "mobile Add iCloud modal with keyboard");
    rt.try_click("add-account-email")
        .expect("focus iCloud email");
    send_text(&mut rt, "victim@icloud.com");
    rt.try_click("add-account-password")
        .expect("focus iCloud password");
    send_text(&mut rt, "app-pass-ok");
    rt.try_click("add-account-submit")
        .expect("submit Add iCloud Account");
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.add_account.open, "Add Account modal must close");
    assert!(
        rt.state.accounts.iter().any(|a| a.id == victim_id),
        "new iCloud account must be present"
    );
    assert!(
        cred_store
            .read(&account_service_name(victim_id))
            .unwrap()
            .is_some(),
        "iCloud credential must be persisted in Keychain"
    );

    seed_account_data(
        &store_check,
        victim_id,
        "t-victim",
        "<victim@icloud.com>",
        "Victim Thread",
    );
    rt.state.refresh_inbox().unwrap();
    rt.state.outbox_items = store_check.list_outbox().unwrap();
    rt.state.drafts = store_check.list_drafts().unwrap();
    assert_eq!(rt.state.unread_badge_count(), 2);
    assert_eq!(badge_sink.latest(), Some(2));
    assert_eq!(rt.state.outbox_items.len(), 2);
    assert_eq!(rt.state.drafts.len(), 2);

    // 2. Simulate NeedsSignIn and verify re-authentication button & flow
    if let Some(mgr_ref) = rt.state.account_manager.as_ref() {
        mgr_ref.mark_needs_sign_in(victim_id).unwrap();
    }
    if let Some(a) = rt.state.accounts.iter_mut().find(|a| a.id == victim_id) {
        a.status = AccountStatus::NeedsSignIn;
    }
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_scroll_touch_target(&rt, &format!("settings-account-reauth-{victim_id}"));
    rt.try_click(&format!("settings-account-reauth-{victim_id}"))
        .expect("tap Sign in again");
    assert!(rt.find("add-account-modal").is_some());
    rt.try_click("add-account-password")
        .expect("focus reauth password");
    send_text(&mut rt, "app-pass-ok");
    rt.try_click("add-account-submit").expect("submit reauth");
    assert!(!rt.state.add_account.open);
    assert_eq!(
        rt.state
            .accounts
            .iter()
            .find(|a| a.id == victim_id)
            .unwrap()
            .status,
        AccountStatus::Connected
    );

    // 3. Remove victim Account: verify confirmation layout >= 44pt & zero overflow, then confirm
    rt.try_click(&format!("settings-account-remove-{victim_id}"))
        .expect("tap Remove on victim account");
    assert_no_overflow(&rt, "mobile Settings -> Accounts remove confirmation");
    assert_scroll_touch_target(&rt, &format!("settings-account-remove-cancel-{victim_id}"));
    assert_scroll_touch_target(&rt, &format!("settings-account-remove-confirm-{victim_id}"));

    rt.try_click(&format!("settings-account-remove-confirm-{victim_id}"))
        .expect("confirm Remove forever");

    assert_eq!(rt.state.accounts.len(), 1);
    assert_eq!(rt.state.accounts[0].id, keep_id);
    assert_eq!(rt.state.all_rows.len(), 2);
    assert!(rt.state.all_rows.iter().all(|r| r.account_id == keep_id));
    assert_eq!(rt.state.outbox_items.len(), 1);
    assert_eq!(rt.state.drafts.len(), 1);
    assert_eq!(rt.state.unread_badge_count(), 1);
    assert_eq!(badge_sink.latest(), Some(1));

    // Keychain item deleted
    assert!(
        cred_store
            .read(&account_service_name(victim_id))
            .unwrap()
            .is_none(),
        "Keychain item for removed Account must be deleted"
    );
    assert!(
        cred_store
            .read(&account_service_name(keep_id))
            .unwrap()
            .is_some(),
        "Keychain item for surviving Account must remain"
    );

    // accounts.json updated
    let persisted_records = read_accounts_file(&accounts_path).unwrap();
    assert_eq!(persisted_records.len(), 1);
    assert_eq!(persisted_records[0].id, keep_id);

    // All SQLite tables cleaned for victim_id only
    store_check
        .with_reader(move |conn| {
            let tables = [
                ("accounts", "id"),
                ("mailboxes", "account_id"),
                ("messages", "account_id"),
                ("threads", "account_id"),
                ("pending_changes", "account_id"),
                ("muted_threads", "account_id"),
                ("outbox", "account_id"),
                ("drafts", "account_id"),
                ("draft_deletions", "account_id"),
                ("thread_refs", "account_id"),
                ("identities", "account_id"),
                ("snoozes", "account_id"),
                ("reminders", "account_id"),
            ];
            for (table, col) in tables {
                let v_cnt: i64 = conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {col} = ?1"),
                    params![victim_id],
                    |r| r.get(0),
                )?;
                let k_cnt: i64 = conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {col} = ?1"),
                    params![keep_id],
                    |r| r.get(0),
                )?;
                assert_eq!(v_cnt, 0, "{table} still has rows for removed Account");
                let expected_k = if table == "threads" { 2 } else { 1 };
                assert_eq!(k_cnt, expected_k, "{table} lost row for surviving Account");
            }
            let orphan_bodies: i64 = conn.query_row(
                "SELECT count(*) FROM bodies WHERE message_id NOT IN (SELECT id FROM messages)",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(orphan_bodies, 0, "bodies table still has orphaned rows");
            Ok(())
        })
        .unwrap();
}

#[test]
fn remove_account_without_manager_also_cleans_accounts_json_keychain_and_sqlite() {
    let tmp = TempDir::new("remove-no-mgr");
    let store = Store::open(&tmp.db).unwrap();
    let cred_store: Arc<dyn CredentialStore> = Arc::new(InMemoryCredentialStore::new());
    let victim_id = "imap:bye@example.com";
    let accounts_path = accounts_file_path(&tmp.dir);
    write_accounts_file(
        &accounts_path,
        &[AccountRecord {
            id: victim_id.to_string(),
            kind: AccountKind::Imap,
            email: "bye@example.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        }],
    )
    .unwrap();
    cred_store
        .write(
            &account_service_name(victim_id),
            victim_id,
            br#"{"password":"pw"}"#,
        )
        .unwrap();
    store
        .upsert_account(victim_id, AccountKind::Imap, "bye@example.com")
        .unwrap();
    seed_account_data(&store, victim_id, "t-bye", "<bye@example.com>", "Bye");

    let mut app = NormieApp::with_config(
        store.clone(),
        Vec::new(),
        Appearance::default(),
        ColorMode::Dark,
        "normie".to_string(),
        Some(tmp.settings_path.clone()),
        tmp.themes_dir.clone(),
    )
    .unwrap()
    .with_accounts(vec![Account {
        id: victim_id.to_string(),
        kind: AccountKind::Imap,
        email: "bye@example.com".to_string(),
        status: AccountStatus::Connected,
        identities: Vec::new(),
    }])
    .with_accounts_path(accounts_path.clone())
    .with_credential_store(Arc::clone(&cred_store));

    app.remove_account(victim_id);

    assert!(app.accounts.is_empty());
    assert!(app.outbox_items.is_empty());
    assert!(app.drafts.is_empty());
    assert!(
        cred_store
            .read(&account_service_name(victim_id))
            .unwrap()
            .is_none()
    );
    assert!(read_accounts_file(&accounts_path).unwrap().is_empty());
    assert!(store.unified_inbox(10).unwrap().is_empty());
}

#[test]
fn mobile_settings_splits_notifications_and_reordering_393x852() {
    let tmp = TempDir::new("splits");
    let splits_path = tmp.dir.join("splits.json");
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "fake:me@example.com";
    store
        .upsert_account(acct_id, AccountKind::Fake, "me@example.com")
        .unwrap();
    store
        .with_writer_for_test(move |conn| {
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('vip@example.com', 'VIP Contact', 1, 1, 1000)",
                [],
            )?;
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, is_list, sender)
                 VALUES (?1, 't-imp', 'Important Ping', 'VIP Contact', 6000, 'hey', 1, 1, 1, 0, 'vip@example.com')",
                params![acct_id],
            )?;
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, is_list, sender)
                 VALUES (?1, 't-news', 'Weekly Digest', 'News', 5000, 'read', 1, 1, 1, 1, 'news@example.com')",
                params![acct_id],
            )?;
            Ok(())
        })
        .unwrap();

    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let notify_init = Arc::clone(&notify_sink) as Arc<dyn normie_app::shell::NotificationSink>;
    let store_check = store.clone();
    let splits_init = splits_path.clone();
    let settings_path = tmp.settings_path.clone();
    let themes_dir = tmp.themes_dir.clone();

    let mut rt = App::new(app_spec(|| unreachable!("App::init overrides")))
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
            .with_splits_path(splits_init)
            .with_notification_sink(notify_init)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_top = 59.0;
    let safe_bottom = 34.0;
    rt.set_safe_area([safe_top, 0.0, safe_bottom, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Initial pill strip order: important before newsletters
    let imp_x_before = rt.presented("split-tab-important").unwrap().0[0];
    let news_x_before = rt.presented("split-tab-newsletters").unwrap().0[0];
    assert!(imp_x_before < news_x_before);

    // Open Settings -> Splits
    rt.try_click("settings-open-btn").expect("open Settings");
    rt.try_click("settings-tab-splits")
        .expect("open Splits tab");
    assert_eq!(rt.state.settings_tab, SettingsTab::Splits);
    assert_no_overflow(&rt, "mobile Settings -> Splits");

    for key in [
        "split-notify-important",
        "split-notify-newsletters",
        "split-up-newsletters",
        "split-down-newsletters",
    ] {
        assert_scroll_touch_target(&rt, key);
    }
    for hidden_key in [
        "split-new-btn",
        "split-edit-newsletters",
        "split-delete-newsletters",
        "settings-split-form",
    ] {
        assert!(
            rt.find(hidden_key).is_none(),
            "desktop Split rule control {hidden_key} must be hidden on mobile"
        );
    }

    // Toggle per-Split notification flags: Newsletters ON, Important OFF
    rt.try_click("split-notify-newsletters")
        .expect("toggle newsletters notify ON");
    rt.try_click("split-notify-important")
        .expect("toggle important notify OFF");

    let persisted = load_splits_file(&splits_path, &rt.state.split_accounts());
    assert!(
        persisted
            .splits
            .iter()
            .any(|s| s.id == "newsletters" && s.notify),
        "newsletters notify must be persisted true"
    );
    assert!(
        persisted
            .splits
            .iter()
            .any(|s| s.id == "important" && !s.notify),
        "important notify must be persisted false"
    );

    // Foreground arrival notifications respect toggled Split flags
    let imp_key = thread_row_key(acct_id, "t-imp");
    let news_key = thread_row_key(acct_id, "t-news");
    let emitted = rt
        .state
        .on_arrived_threads_at(&[imp_key.clone(), news_key.clone()], 1_700_000_000_000);
    assert_eq!(emitted, 1);
    let posted = notify_sink.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].thread_key, news_key);

    // Background refresh path (BGAppRefreshTask reading splits.json) also respects toggled flags
    let bg_sink = RecordingNotificationSink::default();
    let mut bg_recent = std::collections::HashMap::new();
    let bg_emitted = notify_arrived_threads(
        &store_check,
        &persisted.splits,
        None,
        &[imp_key, news_key.clone()],
        &mut bg_recent,
        1_700_000_000_000,
        &bg_sink,
    );
    assert_eq!(bg_emitted, 1);
    assert_eq!(bg_sink.posted()[0].thread_key, news_key);

    // Reorder Newsletters up twice (past Other and Important, right after Inbox)
    rt.try_click("split-up-newsletters")
        .expect("move newsletters up 1");
    rt.try_click("split-up-newsletters")
        .expect("move newsletters up 2");

    let persisted_reordered = load_splits_file(&splits_path, &rt.state.split_accounts());
    let order_ids: Vec<&str> = persisted_reordered
        .entries
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(
        order_ids,
        vec!["inbox", "newsletters", "important", "other", "vip"]
    );

    // Close Settings and verify top Split pill strip reflects new order immediately
    rt.try_click("settings-close-btn").expect("close Settings");
    let news_x_after = rt.presented("split-tab-newsletters").unwrap().0[0];
    let imp_x_after = rt.presented("split-tab-important").unwrap().0[0];
    assert!(
        news_x_after < imp_x_after,
        "top pill strip must reflect reordered Splits: newsletters x={news_x_after}, important x={imp_x_after}"
    );
}

#[test]
fn account_removal_refreshes_outbox_bg_handler_and_prunes_undo_stack() {
    use std::sync::Mutex;

    let tmp = TempDir::new("remove-outbox-undo");
    let store = Store::open(&tmp.db).unwrap();
    let keep_id = "imap:keep@example.com";
    let victim_id = "imap:victim@example.com";
    for (id, email) in [
        (keep_id, "keep@example.com"),
        (victim_id, "victim@example.com"),
    ] {
        store.upsert_account(id, AccountKind::Imap, email).unwrap();
    }
    seed_account_data(&store, keep_id, "t-keep", "<keep@example.com>", "Keep");
    seed_account_data(
        &store,
        victim_id,
        "t-victim",
        "<victim@example.com>",
        "Victim",
    );

    let bg_events: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let bg_events_cb = Arc::clone(&bg_events);

    let mut app = NormieApp::with_config(
        store.clone(),
        Vec::new(),
        Appearance::default(),
        ColorMode::Dark,
        "normie".to_string(),
        Some(tmp.settings_path.clone()),
        tmp.themes_dir.clone(),
    )
    .unwrap()
    .with_accounts(vec![
        Account {
            id: keep_id.to_string(),
            kind: AccountKind::Imap,
            email: "keep@example.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
        Account {
            id: victim_id.to_string(),
            kind: AccountKind::Imap,
            email: "victim@example.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
    ])
    .with_outbox_bg_task_handler(Arc::new(move |active| {
        bg_events_cb.lock().unwrap().push(active);
    }));

    // Enqueue an immediate Outbox item for victim_id (activates background task handler).
    let now_ms = normie_core::current_epoch_ms();
    store
        .enqueue_outbox(
            &OutgoingMessage {
                account_id: victim_id.to_string(),
                from: Address {
                    name: None,
                    address: "victim@example.com".to_string(),
                },
                to: vec![Address {
                    name: None,
                    address: "to@example.com".to_string(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Immediate".to_string(),
                body: "hi".to_string(),
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
                remind_at: None,
            },
            "<immediate-victim@example.com>",
            now_ms + 5_000,
            now_ms,
        )
        .unwrap();
    app.refresh_outbox();
    assert_eq!(bg_events.lock().unwrap().as_slice(), &[true]);

    // Push undo_stack entries for both accounts.
    let keep_idx = app
        .rows
        .iter()
        .position(|r| r.account_id == keep_id)
        .unwrap();
    app.selected = keep_idx;
    assert!(app.toggle_selected_star(None));
    let victim_idx = app
        .rows
        .iter()
        .position(|r| r.account_id == victim_id)
        .unwrap();
    app.selected = victim_idx;
    assert!(app.toggle_selected_star(None));
    assert_eq!(app.undo_stack.len(), 2);

    // Removing victim_id must call refresh_outbox() -> handler(false) and prune victim undo entries.
    app.remove_account(victim_id);
    assert_eq!(bg_events.lock().unwrap().as_slice(), &[true, false]);
    assert_eq!(app.undo_stack.len(), 1);
    assert_eq!(app.undo_stack[0].prev.account_id, keep_id);
}

#[test]
fn mobile_settings_accounts_surfaces_redacted_sync_error_and_copies_diagnostics() {
    use normie_sync::sync_engine::AccountSyncStatus;

    let tmp = TempDir::new("sync_error");
    let store = Store::open(&tmp.db).unwrap();
    let keep_id = "gmail:chris@example.com";
    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: keep_id.to_string(),
                    kind: AccountKind::Gmail,
                    email: "chris@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.state.set_sync_status(
        keep_id,
        AccountSyncStatus::Error(
            "OAuth failed Bearer secret-tok-123 access_token=tok-abc".to_string(),
        ),
    );
    rt.state.open_settings(SettingsTab::Accounts);
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_no_overflow(&rt, "mobile Settings -> Accounts sync error");
    assert!(
        rt.find(&format!("settings-account-error-{keep_id}"))
            .is_some()
    );
    assert_scroll_touch_target(&rt, &format!("settings-account-copy-error-{keep_id}"));

    let a11y = rt.accessibility_json().to_string();
    assert!(
        !a11y.contains("secret-tok-123") && !a11y.contains("tok-abc"),
        "raw token leaked in Settings UI: {a11y}"
    );
    assert!(
        a11y.contains("<redacted>"),
        "expected redacted error in Settings UI: {a11y}"
    );

    rt.try_click(&format!("settings-account-copy-error-{keep_id}"))
        .expect("tap Copy error");
    rt.frame(1.0 / 60.0);

    let copied = rt
        .take_copy_request()
        .expect("expected clipboard copy request from Copy error");
    let copied_str: &str = &copied;
    assert!(
        copied_str.contains("chris@example.com")
            && copied_str.contains("<redacted>")
            && !copied_str.contains("secret-tok-123")
            && !copied_str.contains("tok-abc"),
        "unexpected copied sync error diagnostic: {copied_str}"
    );
    assert!(
        rt.state
            .toasts
            .iter()
            .any(|t| t.text == "Copied sync error"),
        "expected Copied sync error toast"
    );
}
