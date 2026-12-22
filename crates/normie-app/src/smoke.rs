//! Extensible `rune-headless` smoke suite verifying fonts, virtualized `Unified Inbox`,
//! `j`/`k` navigation, `Done` persistence, Appearance/Themes, Command Palette, and `--tree`.

use crate::app::{MailCheck, MailCheckOutcome, NormieApp, app_spec};
use crate::attachments::{
    AttachmentOpenChooser, AttachmentOpener, AttachmentSaveChooser, AttachmentService,
};
#[cfg(target_os = "macos")]
use crate::commands::configure_app_menus;
use crate::commands::dispatch_command;
use crate::credentials::RuneCredentialStore;
use crate::shell::RecordingNotificationSink;
#[cfg(target_os = "macos")]
use crate::shell::{MemoryLoginItemBackend, RecordingTraySink, build_tray_icon};
use crate::ui::palette;
#[cfg(target_os = "macos")]
use crate::updater::{
    CodeSignPolicy, DEFAULT_UPDATE_FEED_URL, UPDATE_FEED_ENV, UpdateState, Updater, UpdaterConfig,
    sha256_file_hex,
};
use normie_core::config::{Appearance, ColorMode, load_settings_or_default};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{
    Account, AccountKind, AccountStatus, Address, Identity, Mailbox, MailboxRole, RemoteHeader,
    SyncState,
};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
#[cfg(target_os = "macos")]
use normie_core::keymap::{DEFAULT_ACTIONS, merge_keymap};
use normie_core::safe_storage::{accounts_file_path, read_accounts_file};
use normie_core::snippets::load_snippets_file;
use normie_core::splits::load_splits_file;
use normie_core::store::{ApplyChangesBatch, BodyInput, MAX_REJECTIONS, Store};
use normie_core::themes::ThemeType;
#[cfg(target_os = "macos")]
use normie_core::watcher::{ConfigWatcher, DEFAULT_DEBOUNCE, WatchEvent};
use normie_sync::accounts::AccountManager;
use normie_sync::mock_imap::{MockImapServer, MockImapState};
use normie_sync::sync_engine::{AccountSyncStatus, ChangeRollbackNotice};
#[cfg(target_os = "macos")]
use rune::login_item::LoginItemStatus;
use rune::{
    App, Env, Family, Haptic, HapticOutcome, ImpactStrength, Key, KeyEvent, Mods, TextStyle,
    TouchPhase,
};
#[cfg(all(target_os = "macos", any(debug_assertions, feature = "tooling")))]
use serde_json::json;
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static SMOKE_SEQ: AtomicUsize = AtomicUsize::new(1);

fn overflow_warnings_excluding_split_measure(
    rt: &rune::Runtime<NormieApp>,
) -> Vec<rune::OverflowWarning> {
    rt.overflow_warnings()
        .into_iter()
        // `split-measure-row` is an intentionally offscreen, unclipped measurement strip.
        .filter(|w| w.path != "root/split-measure-row")
        .collect()
}

#[derive(Default)]
struct SmokeAttachmentOpener {
    opened: Mutex<Vec<(PathBuf, Vec<u8>)>>,
}

impl AttachmentOpener for SmokeAttachmentOpener {
    fn open_file(&self, path: &Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("read opened smoke file: {e}"))?;
        if let Ok(mut g) = self.opened.lock() {
            g.push((path.to_path_buf(), bytes));
        }
        Ok(())
    }
}

struct SmokeSaveChooser {
    dest: PathBuf,
}

impl AttachmentSaveChooser for SmokeSaveChooser {
    fn choose_save_path(
        &self,
        _suggested_filename: &str,
        _default_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, String> {
        Ok(Some(self.dest.clone()))
    }
}

struct SmokeOpenChooser {
    paths: Vec<PathBuf>,
}

impl AttachmentOpenChooser for SmokeOpenChooser {
    fn choose_open_paths(&self, _default_dir: Option<&Path>) -> Result<Vec<PathBuf>, String> {
        Ok(self.paths.clone())
    }
}

struct TempSmokeDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempSmokeDir {
    fn new() -> Result<Self, String> {
        let id = SMOKE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-rune-smoke-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create smoke dir: {e}"))?;
        let db = dir.join("normie-smoke.sqlite");
        Ok(Self { dir, db })
    }
}

impl Drop for TempSmokeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_cmd(rt: &mut rune::Runtime<NormieApp>, ch: char) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn send_shift_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init overrides AppSpec::init")
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum StubFeedMode {
    Current,
    Broken,
    Valid,
}

#[cfg(target_os = "macos")]
struct StubUpdateFeed {
    url: String,
    mode: Arc<Mutex<StubFeedMode>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl StubUpdateFeed {
    fn start(zip_bytes: Vec<u8>, zip_sha256: String) -> Result<Self, String> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind stub update feed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set nonblocking on stub feed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("stub feed local_addr: {e}"))?
            .port();
        let base_url = format!("http://127.0.0.1:{port}");
        let feed_url = format!("{base_url}/latest-mac.json");
        let mode = Arc::new(Mutex::new(StubFeedMode::Current));
        let mode_srv = Arc::clone(&mode);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let zip_size = zip_bytes.len() as u64;

        let handle = thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let cur = *mode_srv.lock().unwrap();
                        let (status, ct, body) = if path == "/latest-mac.json" {
                            match cur {
                                StubFeedMode::Current => (204, "text/plain", Vec::new()),
                                StubFeedMode::Broken => (
                                    200,
                                    "application/json",
                                    format!(
                                        r#"{{"version":"99.0.0","url":"{base_url}/missing.zip","sha256":"{}","size":128,"notes":"Broken smoke release"}}"#,
                                        "f".repeat(64)
                                    )
                                    .into_bytes(),
                                ),
                                StubFeedMode::Valid => (
                                    200,
                                    "application/json",
                                    format!(
                                        r#"{{"version":"99.0.0","url":"{base_url}/Normie-99.0.0-arm64-mac.zip","sha256":"{zip_sha256}","size":{zip_size},"notes":"Valid smoke release"}}"#
                                    )
                                    .into_bytes(),
                                ),
                            }
                        } else if path == "/Normie-99.0.0-arm64-mac.zip" {
                            (200, "application/zip", zip_bytes.clone())
                        } else {
                            (404, "text/plain", b"not found".to_vec())
                        };
                        let reason = match status {
                            200 => "OK",
                            204 => "No Content",
                            404 => "Not Found",
                            _ => "Error",
                        };
                        let head = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            url: feed_url,
            mode,
            stop,
            handle: Some(handle),
        })
    }

    fn serve(&self, mode: StubFeedMode) {
        *self.mode.lock().unwrap() = mode;
    }
}

#[cfg(target_os = "macos")]
impl Drop for StubUpdateFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(target_os = "macos")]
fn build_smoke_app_bundle(parent: &Path, version: &str) -> Result<PathBuf, String> {
    let app = parent.join("Normie.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    std::fs::create_dir_all(&macos).map_err(|e| format!("create smoke app MacOS: {e}"))?;
    std::fs::create_dir_all(&resources).map_err(|e| format!("create smoke app Resources: {e}"))?;
    std::fs::copy("/usr/bin/true", macos.join("Normie"))
        .map_err(|e| format!("copy smoke bundle binary: {e}"))?;
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>Normie</string>
  <key>CFBundleIdentifier</key>
  <string>dev.normie.app</string>
  <key>CFBundleName</key>
  <string>Normie</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
</dict>
</plist>
"#
    );
    std::fs::write(contents.join("Info.plist"), plist)
        .map_err(|e| format!("write smoke Info.plist: {e}"))?;
    std::fs::write(contents.join("PkgInfo"), b"APPL????")
        .map_err(|e| format!("write smoke PkgInfo: {e}"))?;
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app)
        .status()
        .map_err(|e| format!("codesign smoke bundle: {e}"))?;
    if !status.success() {
        return Err(format!("codesign smoke bundle failed ({status})"));
    }
    Ok(app)
}

/// Runs the `rune-headless` smoke suite against a seeded fake SQLite store.
pub fn run_smoke_suite() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed smoke store: {e}"))?;

    // Add a second Account so per-Account Splits, Account filter bar, and unread counts are exercised.
    const WORK_ACCOUNT_ID: &str = "fake:work@acme.com";
    let work_account_id = WORK_ACCOUNT_ID;
    let w1_raw = concat!(
        "From: CEO <ceo@acme.com>\r\n",
        "Reply-To: CEO Office <ceo-replies@acme.com>\r\n",
        "To: Alias <alias@acme.com>, Partner <partner@acme.com>\r\n",
        "Cc: Work <work@acme.com>, Legal <legal@acme.com>\r\n",
        "Subject: Board update\r\n",
        "Message-ID: <board-1@acme.com>\r\n",
        "References: <board-0@acme.com>\r\n",
        "Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Please review the Q4 board deck.\r\n"
    );
    let w1_msg_id = store
        .with_writer(|conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO accounts(id, kind, email) VALUES (?1, 'fake', 'work@acme.com')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO vip(address) VALUES ('ceo@acme.com')",
                [],
            )?;
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, 'w-1', 'Board update', 'CEO', 1699990000000, 'Please review', 1, 1, 1, 0, 0, 'ceo@acme.com', '[]')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.execute(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, snippet, has_body, starred, is_list)
                 VALUES (?1, 'INBOX', 1, 'w-m1', 'w-1', '<board-1@acme.com>', 'Board update', '{\"name\":\"CEO\",\"address\":\"ceo@acme.com\"}', '[{\"name\":\"Alias\",\"address\":\"alias@acme.com\"},{\"name\":\"Partner\",\"address\":\"partner@acme.com\"}]', 1699990000000, '[]', '[\"\\\\Inbox\"]', 1, 1, 'Please review', 1, 0, 0)",
                [WORK_ACCOUNT_ID],
            )?;
            let w1_msg_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, 'w-2', 'Cloud invoice', 'Billing', 1699989000000, 'Receipt attached', 0, 1, 1, 0, 0, 'billing@cloud.test', '[\"Receipts\"]')",
                [WORK_ACCOUNT_ID],
            )?;
            tx.commit()?;
            Ok(w1_msg_id)
        })
        .map_err(|e| format!("seed second smoke account: {e}"))?;
    store
        .store_message_body_raw(w1_msg_id, w1_raw.as_bytes())
        .map_err(|e| format!("store smoke w1 body: {e}"))?;

    let expected_rows = store
        .unified_inbox(100)
        .map_err(|e| format!("query smoke inbox: {e}"))?;
    if expected_rows.len() < 10 {
        return Err(format!(
            "expected >= 10 seeded threads, found {}",
            expected_rows.len()
        ));
    }
    let second_thread_key = expected_rows[1].thread_key.clone();
    let second_account_id = expected_rows[1].account_id.clone();
    let settings_path = tmp.dir.join("settings.json");
    let accounts_path = tmp.dir.join("accounts.json");
    let splits_path = tmp.dir.join("splits.json");
    let snippets_path = tmp.dir.join("snippets.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create smoke themes dir: {e}"))?;
    let init_settings_path = settings_path.clone();
    let init_accounts_path = accounts_path.clone();
    let init_splits_path = splits_path.clone();
    let init_snippets_path = snippets_path.clone();
    let init_themes_dir = themes_dir.clone();

    let fake_account_id = "fake:me@example.com";
    let cred_store = Arc::new(RuneCredentialStore::memory());
    let cred_store_check = Arc::clone(&cred_store);

    let smoke_opener = Arc::new(SmokeAttachmentOpener::default());
    let smoke_opener_check = Arc::clone(&smoke_opener);
    let smoke_saved_path = tmp.dir.join("saved-agenda.txt");
    let smoke_save_chooser = Arc::new(SmokeSaveChooser {
        dest: smoke_saved_path.clone(),
    });
    let smoke_pick_path = tmp.dir.join("smoke-picked.txt");
    let smoke_drop_path = tmp.dir.join("smoke-dropped.png");
    std::fs::write(&smoke_pick_path, b"smoke attachment bytes")
        .map_err(|e| format!("write smoke picked attachment: {e}"))?;
    std::fs::write(&smoke_drop_path, b"\x89PNG\r\n\x1a\nsmoke-drop")
        .map_err(|e| format!("write smoke dropped attachment: {e}"))?;
    let smoke_open_chooser = Arc::new(SmokeOpenChooser {
        paths: vec![smoke_pick_path.clone()],
    });
    let smoke_att_service = AttachmentService::new(smoke_opener, smoke_save_chooser)
        .with_open_chooser(smoke_open_chooser)
        .with_temp_root(tmp.dir.join("open-tmp"));

    // Prepare local NORMIE_UPDATE_FEED stub server and isolated target Normie.app bundle.
    #[cfg(target_os = "macos")]
    let (stub_feed, smoke_updater) = {
        let apps_dir = tmp.dir.join("Applications");
        let build_dir = tmp.dir.join("build-update");
        std::fs::create_dir_all(&apps_dir).map_err(|e| format!("create smoke apps dir: {e}"))?;
        std::fs::create_dir_all(&build_dir).map_err(|e| format!("create smoke build dir: {e}"))?;
        let smoke_target_app = build_smoke_app_bundle(&apps_dir, "0.2.0")?;
        let smoke_new_app = build_smoke_app_bundle(&build_dir, "99.0.0")?;
        let smoke_zip = tmp.dir.join("Normie-99.0.0-arm64-mac.zip");
        let zip_status = Command::new("/usr/bin/ditto")
            .args(["-ck", "--keepParent"])
            .arg(&smoke_new_app)
            .arg(&smoke_zip)
            .status()
            .map_err(|e| format!("ditto smoke zip: {e}"))?;
        if !zip_status.success() {
            return Err(format!("ditto smoke zip failed ({zip_status})"));
        }
        let zip_bytes =
            std::fs::read(&smoke_zip).map_err(|e| format!("read smoke update zip: {e}"))?;
        let zip_sha =
            sha256_file_hex(&smoke_zip).map_err(|e| format!("sha256 smoke update zip: {e}"))?;
        let stub_feed = StubUpdateFeed::start(zip_bytes, zip_sha)?;
        let env_feed = std::env::var(UPDATE_FEED_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let effective_feed = env_feed.unwrap_or_else(|| stub_feed.url.clone());
        if UpdaterConfig::with_feed_override(None).feed_url != DEFAULT_UPDATE_FEED_URL {
            return Err("default updater feed URL mismatch".to_string());
        }
        let mut updater_cfg = UpdaterConfig::with_feed_override(Some(effective_feed));
        updater_cfg.target_app = smoke_target_app;
        updater_cfg.code_sign_policy =
            CodeSignPolicy::Requirement(r#"identifier "dev.normie.app""#.to_string());
        updater_cfg.background_enabled = false;
        (stub_feed, Updater::new(updater_cfg))
    };

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            let mut errors = BTreeMap::new();
            errors.insert(
                fake_account_id.to_string(),
                "Sign-in expired or migration failed".to_string(),
            );
            let app = NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(init_settings_path),
                init_themes_dir,
            )
            .expect("load NormieApp from seeded store")
            .with_accounts(vec![
                Account {
                    id: fake_account_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::NeedsSignIn,
                    identities: Vec::new(),
                },
                Account {
                    id: work_account_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "work@acme.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
            ])
            .with_accounts_path(init_accounts_path)
            .with_splits_path(init_splits_path)
            .with_snippets_path(init_snippets_path)
            .with_sign_in_errors(errors)
            .with_credential_store(cred_store)
            .with_attachment_service(smoke_att_service);
            #[cfg(target_os = "macos")]
            let app = app.with_updater(smoke_updater);
            app
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Verify bundled Geist & Katagami font families measure cleanly without error.
    for family in [
        Family::Sans,
        Family::Mono,
        Family::Named("Geist"),
        Family::Named("Geist Mono"),
        Family::Named("Geist Serif"),
        Family::Named("Katagami Sans"),
        Family::Named("Katagami Round"),
        Family::Named("Katagami Text"),
        Family::Named("Katagami Serif"),
        Family::Named("Katagami Mono"),
    ] {
        let (w, h) = rt.text.measure(
            "Unified Inbox",
            TextStyle::new(13.0, 400.0).family(family),
            2.0,
        );
        if w <= 0.0 || h <= 0.0 {
            return Err(format!("bundled font family {family:?} failed to shape"));
        }
    }

    // Verify virtualized Unified Inbox elements and accessibility tree rendered.
    if rt.find("top-bar").is_none()
        || rt.find("inbox-scroll").is_none()
        || rt.find("sync-badge").is_none()
    {
        return Err(
            "missing top-bar, sync-badge, or inbox-scroll in rendered element tree".to_string(),
        );
    }

    // Verify quiet sync-badge reflects Syncing, Error, and Idle states cleanly.
    rt.state
        .set_sync_status(fake_account_id, AccountSyncStatus::Syncing);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Syncing")
    {
        return Err("sync-badge did not reflect Syncing state".to_string());
    }
    rt.state.set_sync_status(
        fake_account_id,
        AccountSyncStatus::Error("network timeout".to_string()),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Error (network timeout)")
    {
        return Err("sync-badge did not reflect Error state".to_string());
    }
    rt.state
        .set_sync_status(fake_account_id, AccountSyncStatus::Idle);
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    // "Check for New Mail" reports progress and its outcome through the same badge.
    let checked_id = fake_account_id.to_string();
    rt.state.sync_requester = Some(std::sync::Arc::new(move || vec![checked_id.clone()]));
    dispatch_command(&mut rt.state, "mail.check", None);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Checking for new mail")
    {
        return Err("sync-badge did not show a mail check in progress".to_string());
    }
    rt.state
        .set_sync_status(fake_account_id, AccountSyncStatus::Idle);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt.accessibility_json().to_string().contains("No new mail") {
        return Err("sync-badge did not show the mail check outcome".to_string());
    }
    rt.state.sync_requester = None;
    rt.state.mail_check = crate::app::MailCheck::Idle;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let first_row_key = format!(
        "row-{}-{}",
        rt.state.rows[0].account_id, rt.state.rows[0].thread_key
    );
    if rt.find(&first_row_key).is_none() {
        return Err(format!(
            "first virtualized row {first_row_key} not rendered"
        ));
    }
    let a11y = rt.accessibility_json().to_string();
    if !a11y.contains("Unified Inbox") {
        return Err("accessibility tree missing 'Unified Inbox'".to_string());
    }

    // Verify fake-Account needs-sign-in banner and retry affordance in rune-headless.
    let retry_key = format!("retry-sign-in-{fake_account_id}");
    if rt.find("needs-sign-in-banner").is_none() || rt.find(&retry_key).is_none() {
        return Err("missing needs-sign-in-banner or retry button for fake Account".to_string());
    }
    if !a11y.contains("Sign in again") {
        return Err("accessibility tree missing 'Sign in again' retry affordance".to_string());
    }
    rt.click(&retry_key);
    if rt.state.accounts[0].status != AccountStatus::Connected {
        return Err("clicking fake-Account retry must transition status to Connected".to_string());
    }
    if rt.find("needs-sign-in-banner").is_some() {
        return Err("needs-sign-in-banner should disappear after successful retry".to_string());
    }
    if cred_store_check
        .read(&account_service_name(fake_account_id))
        .map_err(|e| format!("read retried credential: {e}"))?
        .is_none()
    {
        return Err("retried fake Account did not persist credential".to_string());
    }

    // Verify Reader open (Enter on The Normie Weekly), Shadow DOM + CSP default blocking,
    // `i` session unlock, `Shift+I` permanent sender allowlist, `Cmd+K` Palette + `?` KeyHelp
    // overlays unmounting NativeView cleanly above Reader, and `Escape` close.
    if rt.state.rows[0].subject != "The Normie Weekly" {
        return Err(format!(
            "expected first seeded thread to be 'The Normie Weekly', got '{}'",
            rt.state.rows[0].subject
        ));
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.reader.is_none() {
        return Err("pressing Enter on selected Thread must open Reader".to_string());
    }
    let weekly_row = rt.state.rows[0].clone();
    if weekly_row.unread {
        return Err("opening unread Thread in desktop Reader must clear row.unread".to_string());
    }
    if rt
        .state
        .store
        .thread_row(&weekly_row.account_id, &weekly_row.thread_key)
        .map_err(|e| format!("query weekly thread row: {e}"))?
        .is_none_or(|r| r.unread)
    {
        return Err(
            "opening unread Thread in desktop Reader must mark it read in SQLite".to_string(),
        );
    }
    if rt.find("reader-bar").is_none()
        || rt.find("reader-subject").is_none()
        || rt.find("images-bar").is_none()
        || rt.find("reader-webview").is_none()
    {
        return Err(
            "Reader view missing expected chrome, images-bar, or reader-webview".to_string(),
        );
    }
    if rt.native_views().len() != 1 {
        return Err(format!(
            "expected 1 NativeView when Reader is open, got {}",
            rt.native_views().len()
        ));
    }
    let snapshot_blocked = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot on open".to_string())?;
    if !snapshot_blocked.contains("img-src data:; font-src data:")
        || !snapshot_blocked.contains(r#"<template class="msg-html-template">"#)
        || !snapshot_blocked.contains("data:image/png;base64,")
        || !snapshot_blocked.contains("agenda.txt")
        || !snapshot_blocked.contains(r#"data-mime-type="text/plain""#)
        || snapshot_blocked.contains("cid:weekly-logo@normie.test")
        || snapshot_blocked.contains("<script")
        || snapshot_blocked.contains("tracker.example")
        || snapshot_blocked.contains("javascript:")
    {
        return Err(
            "Reader HTML snapshot failed default CSP / inline cid: / attachment / sanitization check"
                .to_string(),
        );
    }

    // Verify Open & Save attachment actions decode real MIME bytes from seeded Thread.
    let (weekly_msg_id, weekly_att_idx) = rt
        .state
        .reader
        .as_ref()
        .and_then(|r| r.doc.as_ref())
        .and_then(|d| d.messages.first())
        .and_then(|m| m.attachments.first().map(|a| (m.id, a.index)))
        .ok_or_else(|| "missing seeded attachment metadata on The Normie Weekly".to_string())?;
    rt.state
        .handle_reader_attachment("open", weekly_msg_id, weekly_att_idx);
    let opened_ok = smoke_opener_check
        .opened
        .lock()
        .map(|g| {
            g.len() == 1
                && g[0].0.file_name().and_then(|s| s.to_str()) == Some("agenda.txt")
                && g[0].1 == b"1. Review M4\n2. Ship #159\n"
        })
        .unwrap_or(false);
    if !opened_ok {
        return Err("Reader attachment open did not write and open decoded agenda.txt".to_string());
    }
    rt.state
        .handle_reader_attachment("save", weekly_msg_id, weekly_att_idx);
    let saved_bytes = std::fs::read(&smoke_saved_path)
        .map_err(|e| format!("read saved smoke attachment: {e}"))?;
    if saved_bytes != b"1. Review M4\n2. Ship #159\n" {
        return Err("Reader attachment save wrote unexpected bytes".to_string());
    }

    // `i` unlocks remote images for active Thread and reloads CSP.
    send_text(&mut rt, "i");
    if rt.find("images-bar").is_some() {
        return Err("images-bar should hide after pressing 'i'".to_string());
    }
    let snapshot_after_i = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot after 'i'".to_string())?;
    if !snapshot_after_i.contains("img-src data: https: http:")
        || !snapshot_after_i.contains("tracker.example")
    {
        return Err("Reader HTML snapshot did not unlock remote images on 'i'".to_string());
    }

    // Move to next Thread with `j` and back to `The Normie Weekly` with `k`, then `Shift+I`.
    send_text(&mut rt, "j");
    if rt.state.selected != 1 {
        return Err("pressing 'j' inside Reader must advance to next Thread".to_string());
    }
    send_text(&mut rt, "k");
    if rt.state.selected != 0 || rt.find("images-bar").is_none() {
        return Err(
            "pressing 'k' back to The Normie Weekly must restore blocked images-bar".to_string(),
        );
    }
    send_shift_text(&mut rt, "I");
    if !rt
        .state
        .store
        .is_image_sender_allowed("weekly@example.com")
        .map_err(|e| format!("query image_senders: {e}"))?
    {
        return Err("Shift+I must persist sender in image_senders SQLite table".to_string());
    }
    if rt.find("images-bar").is_some() {
        return Err("images-bar should hide after Shift+I permanent sender allow".to_string());
    }

    // `Cmd+K` opens central Command Palette modal above Reader, unmounting NativeView so typing works cleanly.
    send_cmd(&mut rt, 'k');
    if !rt.state.palette.open
        || rt.find("palette-modal").is_none()
        || rt.find("palette-input").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("Cmd+K above Reader must open palette and unmount NativeView".to_string());
    }
    send_text(&mut rt, "b");
    send_text(&mut rt, "a");
    if rt.state.palette.query.text != "ba" {
        return Err(format!(
            "typing into central palette above Reader failed, got '{}'",
            rt.state.palette.query.text
        ));
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.palette.open || rt.native_views().len() != 1 {
        return Err("Escape must close palette and restore Reader NativeView".to_string());
    }

    // `?` Key Help overlay above Reader also unmounts NativeView and restores it on Escape.
    send_shift_text(&mut rt, "?");
    if !rt.state.key_help_open
        || rt.find("key-help-modal").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("'?' above Reader must open Key Help and unmount NativeView".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.key_help_open || rt.native_views().len() != 1 {
        return Err("Escape must close Key Help and restore Reader NativeView".to_string());
    }

    // `l` Label picker above Reader also unmounts NativeView and restores it on Escape.
    send_text(&mut rt, "l");
    if !rt.state.label_picker.open
        || rt.find("label-picker-modal").is_none()
        || !rt.native_views().is_empty()
    {
        return Err("'l' above Reader must open Label picker and unmount NativeView".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.label_picker.open || rt.native_views().len() != 1 {
        return Err("Escape must close Label picker and restore Reader NativeView".to_string());
    }

    // Escape closes Reader back to Unified Inbox.
    send_key(&mut rt, Key::Escape);
    if rt.state.reader.is_some() || rt.find("inbox-scroll").is_none() {
        return Err("Escape inside Reader must return to Unified Inbox".to_string());
    }

    // Verify j / k / Up / Down navigation.
    if rt.state.selected != 0 {
        return Err("initial selection must be 0".to_string());
    }
    send_text(&mut rt, "j");
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after 'j', got {}",
            rt.state.selected
        ));
    }
    send_text(&mut rt, "j");
    if rt.state.selected != 2 {
        return Err(format!(
            "expected selected=2 after second 'j', got {}",
            rt.state.selected
        ));
    }
    send_text(&mut rt, "k");
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after 'k', got {}",
            rt.state.selected
        ));
    }
    send_key(&mut rt, Key::Down);
    if rt.state.selected != 2 {
        return Err(format!(
            "expected selected=2 after Down, got {}",
            rt.state.selected
        ));
    }
    send_key(&mut rt, Key::Up);
    if rt.state.selected != 1 {
        return Err(format!(
            "expected selected=1 after Up, got {}",
            rt.state.selected
        ));
    }

    // Verify marking selected Thread Done starts collapsing immediately (no 150ms blank hold)
    // and settles smoothly well under 250ms, while persisting in SQLite.
    let count_before = rt.state.rows.len();
    let removed_row_key = format!("row-{second_account_id}-{second_thread_key}");
    let next_row_key = rt
        .state
        .rows
        .get(2)
        .map(|r| format!("row-{}-{}", r.account_id, r.thread_key));
    let removed_y = rt.find(&removed_row_key).map(|p| p.1);
    let next_y_before = next_row_key
        .as_deref()
        .and_then(|k| rt.find(k))
        .map(|p| p.1);
    send_text(&mut rt, "e");
    if rt.state.rows.len() != count_before - 1 {
        return Err("pressing 'e' must remove the Done thread from Unified Inbox".to_string());
    }
    if rt
        .state
        .rows
        .iter()
        .any(|r| r.account_id == second_account_id && r.thread_key == second_thread_key)
    {
        return Err("Done thread still present in NormieApp state".to_string());
    }
    if let (Some(target_y), Some(start_y), Some(next_key)) =
        (removed_y, next_y_before, next_row_key.as_deref())
    {
        // Advance 60 fps frames: row must start moving within 2 frames (no 150ms freeze)
        // and settle within 14 frames (~233 ms, vs ~467 ms before).
        let mut first_move_frame: Option<usize> = None;
        let mut settled_frame: Option<usize> = None;
        for f in 0..20 {
            if f > 0 {
                rt.frame(1.0 / 60.0);
            }
            let cur_y = rt.find(next_key).map(|p| p.1);
            if let Some(y) = cur_y {
                if first_move_frame.is_none() && (start_y - y).abs() > 1.0 {
                    first_move_frame = Some(f);
                }
                if (y - target_y).abs() <= 1.0 {
                    settled_frame = Some(f);
                    break;
                }
            }
        }
        if first_move_frame.is_none_or(|f| f > 2) {
            return Err(format!(
                "pressing 'e' delayed before moving following row: first_move_frame={first_move_frame:?} (expected <= 2)"
            ));
        }
        if settled_frame.is_none_or(|f| !(2..=14).contains(&f)) {
            return Err(format!(
                "pressing 'e' should smoothly animate and settle fast: first_move={first_move_frame:?}, settled={settled_frame:?} (expected settled in 2..=14)"
            ));
        }
    }

    // Verify Star (`s`), Read/Unread (`u`), Mute (`m`), Delete (`#`), Undo (`z`), and rollback toast visibility.
    let triage_row = rt.state.rows[rt.state.selected].clone();
    let star_el_key = format!("star-{}-{}", triage_row.account_id, triage_row.thread_key);
    let was_starred = triage_row.starred;
    send_text(&mut rt, "s");
    if rt.state.rows[rt.state.selected].starred == was_starred {
        return Err("pressing 's' must toggle Starred state".to_string());
    }
    if !was_starred && rt.find(&star_el_key).is_none() {
        return Err("starring a Thread must render its Starred indicator".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows[rt.state.selected].starred != was_starred {
        return Err("pressing 'z' must undo Star toggle".to_string());
    }

    let was_unread = rt.state.rows[rt.state.selected].unread;
    send_text(&mut rt, "u");
    if rt.state.rows[rt.state.selected].unread == was_unread {
        return Err("pressing 'u' must toggle Read/Unread state".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows[rt.state.selected].unread != was_unread {
        return Err("pressing 'z' must undo Read/Unread toggle".to_string());
    }

    let rows_before_mute = rt.state.rows.len();
    send_text(&mut rt, "m");
    if rt.state.rows.len() != rows_before_mute - 1 {
        return Err("pressing 'm' must mute and remove Thread from Unified Inbox".to_string());
    }
    if !rt
        .state
        .store
        .is_thread_muted(&triage_row.account_id, &triage_row.thread_key)
        .map_err(|e| format!("query muted_threads: {e}"))?
    {
        return Err("pressing 'm' must persist muted_threads in SQLite".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows.len() != rows_before_mute
        || rt
            .state
            .store
            .is_thread_muted(&triage_row.account_id, &triage_row.thread_key)
            .map_err(|e| format!("query muted_threads after undo: {e}"))?
    {
        return Err("pressing 'z' must undo Mute locally and in SQLite".to_string());
    }

    send_shift_text(&mut rt, "#");
    if rt.state.rows.len() != rows_before_mute - 1 {
        return Err("pressing '#' must delete and remove Thread from Unified Inbox".to_string());
    }
    send_text(&mut rt, "z");
    if rt.state.rows.len() != rows_before_mute {
        return Err("pressing 'z' must undo held Delete and restore Thread".to_string());
    }

    // Verify Label picker (`l`), fuzzy filtering, creating/applying Labels, badges, and Undo (`z`).
    let labels_before = rt.state.rows[rt.state.selected].tags.labels.clone();
    send_text(&mut rt, "l");
    if !rt.state.label_picker.open || rt.find("label-picker-modal").is_none() {
        return Err("pressing 'l' must open Label picker modal".to_string());
    }
    for ch in "rece".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    if rt.find("label-picker-item-Receipts").is_none()
        || rt.find("label-picker-item-Travel").is_some()
    {
        return Err("typing in Label picker must fuzzy-filter Labels".to_string());
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.label_picker.open
        || !rt.state.rows[rt.state.selected]
            .tags
            .labels
            .contains(&"Receipts".to_string())
        || rt
            .find(&format!(
                "label-{}-{}-Receipts",
                triage_row.account_id, triage_row.thread_key
            ))
            .is_none()
    {
        return Err("applying Label from picker must update Thread and render chip".to_string());
    }

    send_text(&mut rt, "l");
    for ch in "SmokeUrgent".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    if rt.find("label-picker-create").is_none() {
        return Err("typing an unknown Label must offer a Create option".to_string());
    }
    send_key(&mut rt, Key::Enter);
    if !rt.state.rows[rt.state.selected]
        .tags
        .labels
        .contains(&"SmokeUrgent".to_string())
        || rt
            .find(&format!(
                "label-{}-{}-SmokeUrgent",
                triage_row.account_id, triage_row.thread_key
            ))
            .is_none()
    {
        return Err(
            "creating and applying a new Label must update Thread and render chip".to_string(),
        );
    }
    send_text(&mut rt, "z");
    send_text(&mut rt, "z");
    if rt.state.rows[rt.state.selected].tags.labels != labels_before {
        return Err("pressing 'z' must undo newly created/applied Labels".to_string());
    }

    // Exercise permanent server rejection rollback + visible toast notification.
    let rb_row = rt.state.rows[rt.state.selected].clone();
    send_text(&mut rt, "e");
    let pending_for_rb = rt
        .state
        .store
        .pending_changes(&rb_row.account_id, 1_800_000_000_000)
        .map_err(|e| format!("query pending_changes for rollback: {e}"))?;
    let rb_change_id = pending_for_rb
        .iter()
        .rfind(|c| c.thread_key == rb_row.thread_key)
        .map(|c| c.id)
        .ok_or_else(|| "missing pending change for rollback smoke step".to_string())?;
    for _ in 0..MAX_REJECTIONS {
        rt.state
            .store
            .change_failed(rb_change_id, "NO permanent rejection", true)
            .map_err(|e| format!("record change_failed: {e}"))?;
    }
    let rb = rt
        .state
        .store
        .rollback_change(rb_change_id)
        .map_err(|e| format!("rollback_change: {e}"))?
        .ok_or_else(|| "expected RollbackResult".to_string())?;
    rt.state.on_change_failed(&ChangeRollbackNotice {
        account_id: rb.account_id,
        thread_key: rb.thread_key,
        subject: rb.subject.clone(),
        error: "NO permanent rejection".to_string(),
    });
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if rt.state.rows.len() != rows_before_mute || rt.find("toasts-region").is_none() {
        return Err("permanent rejection rollback must restore Thread and show toast".to_string());
    }
    if !rt
        .accessibility_json()
        .to_string()
        .contains(&rb_row.subject)
    {
        return Err("rollback toast accessibility label missing Thread subject".to_string());
    }
    let close_toast_key = format!("toast-close-{}", rt.state.toasts[0].id);
    rt.try_click(&close_toast_key)
        .map_err(|e| format!("dismiss rollback toast: {e}"))?;
    if rt.find("toasts-region").is_some() {
        return Err("dismissing rollback toast must clear toasts-region".to_string());
    }
    // Restore selection back to index 1 so subsequent Done checks target fake:me@example.com rows.
    send_text(&mut rt, "k");

    // Verify Appearance settings, grouped Themes, diagonal split preview tiles, and 3-way Color Mode.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings button: {e}"))?;
    if !rt.state.settings_open || rt.find("settings-panel").is_none() {
        return Err("settings-panel did not open".to_string());
    }
    if rt.find("theme-preview-catppuccin").is_none() {
        return Err("missing diagonal split theme-preview-catppuccin tile".to_string());
    }
    rt.try_click("settings-mode-light")
        .map_err(|e| format!("click settings-mode-light: {e}"))?;
    rt.try_click("theme-tile-catppuccin")
        .map_err(|e| format!("click theme-tile-catppuccin: {e}"))?;
    if rt.state.active_theme(true).theme.id != "catppuccin-latte" {
        return Err(format!(
            "expected catppuccin-latte in Light mode, got {}",
            rt.state.active_theme(true).theme.id
        ));
    }
    // Single-look dark theme renders dark while preserving saved ColorMode::Light
    rt.try_click("theme-tile-dracula")
        .map_err(|e| format!("click theme-tile-dracula: {e}"))?;
    if rt.state.color_mode != ColorMode::Light
        || rt.state.active_theme(false).theme.theme_type != ThemeType::Dark
    {
        return Err(
            "single-look theme must render in its look without mutating saved ColorMode"
                .to_string(),
        );
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.settings_open {
        return Err("Escape must close Settings panel".to_string());
    }

    // Verify Cmd+K Command Palette open, fuzzy filter, arrow & j/k selection, Escape, and Enter execution.
    send_cmd(&mut rt, 'k');
    if !rt.state.palette.open || rt.find("palette-modal").is_none() {
        return Err("Cmd+K must open the Command Palette modal".to_string());
    }
    for ch in ["t", "h", "r", "e", "a", "d"] {
        send_text(&mut rt, ch);
    }
    if rt.state.palette.query.text != "thread" {
        return Err(format!(
            "expected palette query 'thread', got {:?}",
            rt.state.palette.query.text
        ));
    }
    if palette::filtered_items(&rt.state).len() < 2 {
        return Err("expected at least 2 matches for 'thread' in Command Palette".to_string());
    }
    send_key(&mut rt, Key::Down);
    if rt.state.palette.selected != 1 {
        return Err(format!(
            "expected palette selected=1 after Down, got {}",
            rt.state.palette.selected
        ));
    }
    send_key(&mut rt, Key::Up);
    if rt.state.palette.selected != 0 {
        return Err(format!(
            "expected palette selected=0 after Up, got {}",
            rt.state.palette.selected
        ));
    }
    // Tab moves focus to palette-list where j/k also move selection.
    send_key(&mut rt, Key::Tab);
    send_text(&mut rt, "j");
    if rt.state.palette.selected != 1 {
        return Err(format!(
            "expected palette selected=1 after Tab + 'j', got {}",
            rt.state.palette.selected
        ));
    }
    send_text(&mut rt, "k");
    if rt.state.palette.selected != 0 {
        return Err(format!(
            "expected palette selected=0 after 'k', got {}",
            rt.state.palette.selected
        ));
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.palette.open || rt.find("palette-modal").is_some() {
        return Err("Escape must dismiss the Command Palette".to_string());
    }

    // Reopen Command Palette with Cmd+K, filter to "done", and press Enter to mark Done.
    send_cmd(&mut rt, 'k');
    for ch in ["d", "o", "n", "e"] {
        send_text(&mut rt, ch);
    }
    if rt.find("palette-item-thread.done").is_none() {
        return Err("palette missing 'thread.done' when filtering for 'done'".to_string());
    }
    let count_before_palette = rt.state.rows.len();
    send_key(&mut rt, Key::Enter);
    if rt.state.palette.open || rt.find("palette-modal").is_some() {
        return Err("Enter must close Command Palette after running command".to_string());
    }
    if rt.state.rows.len() != count_before_palette - 1
        || rt.state.last_command.as_deref() != Some("thread.done")
    {
        return Err("Executing 'Done' from Cmd+K did not mark thread Done".to_string());
    }

    // Verify '?' Key Help overlay opens, shows shortcuts, and closes with Escape.
    send_shift_text(&mut rt, "?");
    if !rt.state.key_help_open || rt.find("key-help-modal").is_none() {
        return Err("'?' must open the Key Help overlay".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.key_help_open || rt.find("key-help-modal").is_some() {
        return Err("Escape must dismiss the Key Help overlay".to_string());
    }

    // Verify dynamic keymap.json reload updates keybindings, Cmd+K shortcut, and '?' help sheet.
    let keymap_path = tmp.dir.join("keymap.json");
    std::fs::write(
        &keymap_path,
        r#"{"thread.done": "d", "palette.open": "Cmd-P"}"#,
    )
    .map_err(|e| format!("write smoke keymap.json: {e}"))?;
    rt.state.reload_keymap_from_path(&keymap_path);
    rt.frame(1.0 / 60.0);

    let count_before_rebind = rt.state.rows.len();
    send_text(&mut rt, "e");
    if rt.state.rows.len() != count_before_rebind {
        return Err(
            "old 'e' binding should not run thread.done after keymap.json reload".to_string(),
        );
    }
    send_text(&mut rt, "d");
    if rt.state.rows.len() != count_before_rebind - 1 {
        return Err("new 'd' binding from keymap.json must run thread.done".to_string());
    }

    // Rebound Cmd-P opens the Command Palette.
    send_cmd(&mut rt, 'p');
    if !rt.state.palette.open {
        return Err("rebound 'Cmd-P' must open the Command Palette".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // '?' Key Help overlay reflects custom 'D' and '⌘P' bindings.
    send_shift_text(&mut rt, "?");
    let help_a11y = rt.accessibility_json().to_string();
    if !help_a11y.contains("⌘P") {
        return Err("Key Help overlay did not reflect overridden '⌘P' binding".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Verify self-updater via local NORMIE_UPDATE_FEED stub server in rune-headless:
    #[cfg(target_os = "macos")]
    {
        // 1) Up to date (204) via Command Palette (rebound to Cmd-P).
        stub_feed.serve(StubFeedMode::Current);
        send_cmd(&mut rt, 'p');
        for ch in [
            "c", "h", "e", "c", "k", " ", "u", "p", "d", "a", "t", "e", "s",
        ] {
            send_text(&mut rt, ch);
        }
        if rt.find("palette-item-update.check").is_none() {
            return Err("Command Palette missing 'update.check'".to_string());
        }
        send_key(&mut rt, Key::Enter);
        if rt.state.update_state != UpdateState::Idle
            || !rt
                .state
                .update_note
                .as_deref()
                .is_some_and(|n| n.contains("is the latest version"))
            || rt.find("update-note").is_none()
        {
            return Err("Check for Updates (204) did not report latest version".to_string());
        }

        // 2) Broken download via Settings -> General -> Check for Updates -> Error badge (no Ready mark).
        stub_feed.serve(StubFeedMode::Broken);
        rt.try_click("settings-open-btn")
            .map_err(|e| format!("open settings for update check: {e}"))?;
        rt.try_click("settings-tab-general")
            .map_err(|e| format!("open settings general tab: {e}"))?;
        rt.try_click("settings-update-check")
            .map_err(|e| format!("click settings-update-check: {e}"))?;
        send_key(&mut rt, Key::Escape);
        if !matches!(rt.state.update_state, UpdateState::Error { .. })
            || rt.find("update-badge-error").is_none()
            || rt.find("update-badge-ready").is_some()
        {
            return Err("broken update feed did not surface Error state and badge".to_string());
        }

        // 3) Restart to Update when nothing is ready shows "No update is ready" note.
        send_cmd(&mut rt, 'p');
        for ch in [
            "r", "e", "s", "t", "a", "r", "t", " ", "u", "p", "d", "a", "t", "e",
        ] {
            send_text(&mut rt, ch);
        }
        send_key(&mut rt, Key::Enter);
        if !rt
            .state
            .update_note
            .as_deref()
            .is_some_and(|n| n.contains("No update is ready"))
        {
            return Err(
                "Restart to Update with no update ready did not report status note".to_string(),
            );
        }

        // 4) Valid signed release transitions Checking -> Available -> Downloading -> ReadyToRestart.
        rt.state.update_history.clear();
        stub_feed.serve(StubFeedMode::Valid);
        send_cmd(&mut rt, 'p');
        for ch in [
            "c", "h", "e", "c", "k", " ", "u", "p", "d", "a", "t", "e", "s",
        ] {
            send_text(&mut rt, ch);
        }
        send_key(&mut rt, Key::Enter);
        let saw_checking = rt
            .state
            .update_history
            .iter()
            .any(|s| matches!(s, UpdateState::Checking));
        let saw_available =
            rt.state.update_history.iter().any(
                |s| matches!(s, UpdateState::Available { version, .. } if version == "99.0.0"),
            );
        let saw_downloading =
            rt.state.update_history.iter().any(
                |s| matches!(s, UpdateState::Downloading { version, .. } if version == "99.0.0"),
            );
        if !saw_checking
            || !saw_available
            || !saw_downloading
            || !matches!(
                rt.state.update_state,
                UpdateState::ReadyToRestart { ref version, .. } if version == "99.0.0"
            )
            || rt.find("update-badge-ready").is_none()
        {
            return Err(format!(
                "valid stub update did not exercise expected UpdateState transitions: {:?}",
                rt.state.update_history
            ));
        }
        rt.state.apply_update_state(UpdateState::Idle, false);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }

    // Verify Split tabs, unread counts, Account filter bar, overflow fitting, and Settings Splits CRUD.
    if rt.find("split-tab-inbox").is_none() || rt.find("account-filter-bar").is_none() {
        return Err("missing split-tab-inbox or account-filter-bar".to_string());
    }
    let inbox_count = rt.state.rows.len();
    rt.try_click("split-tab-newsletters")
        .map_err(|e| format!("click split-tab-newsletters: {e}"))?;
    if rt.state.active_split_id != "newsletters" || rt.state.rows.len() >= inbox_count {
        return Err("clicking Newsletters Split tab must filter Unified Inbox".to_string());
    }
    send_text(&mut rt, "[");
    if rt.state.active_split_id != "other" {
        return Err(format!(
            "expected '[' to step back to 'other', got {}",
            rt.state.active_split_id
        ));
    }
    rt.try_click("split-tab-inbox")
        .map_err(|e| format!("click split-tab-inbox: {e}"))?;

    // Account filter bar narrows Unified Inbox and updates Split unread counts immediately.
    rt.try_click(&format!("account-filter-{work_account_id}"))
        .map_err(|e| format!("click account filter pill: {e}"))?;
    if rt.state.account_filter.as_deref() != Some(work_account_id) || rt.state.rows.len() != 2 {
        return Err(
            "Account filter pill must narrow Unified Inbox to the selected Account".to_string(),
        );
    }
    if rt
        .state
        .split_summaries()
        .get("inbox")
        .map(|s| s.unread_count)
        != Some(1)
    {
        return Err("Split unread count did not update when Account filter narrowed".to_string());
    }
    send_text(&mut rt, "0");
    if rt.state.account_filter.is_some() || rt.state.rows.len() != inbox_count {
        return Err("pressing '0' must restore All Accounts filter".to_string());
    }

    // Overflow fitting moves extra Split tabs into More when viewport narrows.
    rt.set_viewport((460.0, 820.0), 2.0);
    rt.frame(1.0 / 60.0);
    if rt.find("split-more-btn").is_none() {
        return Err("narrow viewport must show More Splits overflow button".to_string());
    }
    rt.set_viewport((1280.0, 820.0), 2.0);
    rt.frame(1.0 / 60.0);

    // Create and reorder a custom Split in Settings -> Splits and verify live tab bar update.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings for Splits: {e}"))?;
    rt.try_click("settings-tab-splits")
        .map_err(|e| format!("open Splits settings tab: {e}"))?;
    rt.try_click("split-new-btn")
        .map_err(|e| format!("click split-new-btn: {e}"))?;
    rt.try_click("split-form-name")
        .map_err(|e| format!("focus split-form-name: {e}"))?;
    for ch in ["R", "e", "c", "e", "i", "p", "t", "s"] {
        send_text(&mut rt, ch);
    }
    rt.try_click("split-form-label")
        .map_err(|e| format!("focus split-form-label: {e}"))?;
    for ch in ["R", "e", "c", "e", "i", "p", "t", "s"] {
        send_text(&mut rt, ch);
    }
    rt.try_click("split-form-save")
        .map_err(|e| format!("save new Split: {e}"))?;
    rt.scroll_to_top();
    rt.frame(1.0 / 60.0);
    if rt.find("split-row-receipts").is_none() {
        return Err("created 'receipts' Split missing from Settings Splits list".to_string());
    }
    let idx_before = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .ok_or_else(|| "missing receipts entry".to_string())?;
    rt.try_click("split-up-receipts")
        .map_err(|e| format!("reorder receipts Split up: {e}"))?;
    let idx_after = rt
        .state
        .split_entries
        .iter()
        .position(|e| e.id == "receipts")
        .ok_or_else(|| "missing receipts entry after move".to_string())?;
    if idx_after != idx_before - 1 {
        return Err("reordering Split up did not move entry".to_string());
    }
    send_key(&mut rt, Key::Escape);
    if rt.find("split-tab-receipts").is_none() {
        rt.try_click("split-more-btn")
            .map_err(|e| format!("open More Splits to check receipts: {e}"))?;
        if rt.find("split-more-item-receipts").is_none() {
            return Err(
                "newly created Split must appear live in header tab bar or More menu".to_string(),
            );
        }
        send_key(&mut rt, Key::Escape);
        if rt.state.split_more_open {
            return Err("Escape must close More Splits menu".to_string());
        }
    }

    // Verify `/` opens Search overlay, live FTS5 filtering works, j/k/Arrow selection works,
    // Escape dismisses cleanly, and Enter opens matching Thread in Reader.
    send_text(&mut rt, "/");
    if !rt.state.search.open
        || rt.find("search-modal").is_none()
        || rt.find("search-input").is_none()
    {
        return Err("pressing '/' must open search-modal with search-input".to_string());
    }
    for ch in ["b", "u", "d", "g", "e", "t"] {
        send_text(&mut rt, ch);
    }
    if rt.state.search.results.is_empty() {
        return Err("expected FTS5 search results for 'budget'".to_string());
    }
    if rt.state.search.results.len() > 1 {
        send_key(&mut rt, Key::Down);
        if rt.state.search.selected != 1 {
            return Err("Down arrow in Search must move selected result to 1".to_string());
        }
        send_key(&mut rt, Key::Up);
        if rt.state.search.selected != 0 {
            return Err("Up arrow in Search must move selected result back to 0".to_string());
        }
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.search.open || rt.find("search-modal").is_some() {
        return Err("Escape must dismiss Search overlay cleanly".to_string());
    }

    // Reopen `/`, filter for `Weekly`, and press Enter to open in Reader.
    send_text(&mut rt, "/");
    for ch in ["W", "e", "e", "k", "l", "y"] {
        send_text(&mut rt, ch);
    }
    if rt.state.search.results.is_empty() {
        return Err("expected FTS5 search result for 'Weekly'".to_string());
    }
    let weekly_search_key = rt.state.search.results[0].key.clone();
    send_key(&mut rt, Key::Enter);
    if rt.state.search.open
        || rt.state.reader.as_ref().map(|r| r.key.as_str()) != Some(weekly_search_key.as_str())
    {
        return Err(
            "Enter on Search result must close Search and open Thread in Reader".to_string(),
        );
    }
    send_key(&mut rt, Key::Escape);
    if rt.state.reader.is_some() {
        return Err("Escape in Reader opened from Search must return to Inbox".to_string());
    }

    // Verify 'c' opens pure Rune TextEdit Composer, Cmd+Enter queues in Outbox with undo toast,
    // and clicking Undo within the hold window cancels send and restores the draft in Composer.
    send_text(&mut rt, "c");
    if rt.state.composer.is_none()
        || rt.find("composer-modal").is_none()
        || rt.find("composer-to").is_none()
        || rt.find("composer-subject").is_none()
        || rt.find("composer-body").is_none()
    {
        return Err("pressing 'c' must open the pure Rune TextEdit Composer".to_string());
    }
    rt.try_click("composer-copies-btn")
        .map_err(|e| format!("click composer-copies-btn: {e}"))?;
    rt.try_click("composer-to")
        .map_err(|e| format!("focus composer-to: {e}"))?;
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-bcc")
        .map_err(|e| format!("focus composer-bcc: {e}"))?;
    for ch in "secret@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject")
        .map_err(|e| format!("focus composer-subject: {e}"))?;
    for ch in "Smoke Subject".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body")
        .map_err(|e| format!("focus composer-body: {e}"))?;
    for ch in "Hello **smoke**".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    if rt.state.composer.is_some()
        || rt.find("outbox-toast").is_none()
        || rt.find("outbox-undo-btn").is_none()
    {
        return Err("Cmd+Enter in Composer must queue Outbox item and show undo toast".to_string());
    }
    let queued = rt
        .state
        .store
        .list_outbox()
        .map_err(|e| format!("list outbox in smoke: {e}"))?;
    if queued.len() != 1 || queued[0].message.bcc.len() != 1 {
        return Err("Outbox did not persist queued message with Bcc".to_string());
    }
    rt.try_click("outbox-undo-btn")
        .map_err(|e| format!("click outbox-undo-btn: {e}"))?;
    if rt.find("outbox-toast").is_some()
        || !rt
            .state
            .store
            .list_outbox()
            .map_err(|e| format!("list outbox after undo: {e}"))?
            .is_empty()
    {
        return Err("clicking Undo must cancel the queued Outbox item".to_string());
    }
    let restored = rt
        .state
        .composer
        .as_ref()
        .ok_or_else(|| "clicking Undo must reopen the draft in Composer".to_string())?;
    if restored.to.formatted() != "alice@example.com"
        || restored.bcc.formatted() != "secret@example.com"
        || restored.subject.text != "Smoke Subject"
        || restored.body.text != "Hello **smoke**"
    {
        return Err("Undo did not restore To/Bcc/Subject/Body in Composer".to_string());
    }

    // Exercise WhenPicker in Composer for Reminder and Send Later.
    rt.try_click("composer-remind-btn")
        .map_err(|e| format!("click composer-remind-btn: {e}"))?;
    if !rt.state.when_picker.open || rt.find("when-picker-modal").is_none() {
        return Err("Reminder button must open WhenPicker modal".to_string());
    }
    for ch in "in 2 hours".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.when_picker.open
        || rt
            .state
            .composer
            .as_ref()
            .and_then(|c| c.remind_at)
            .is_none()
        || rt.find("composer-reminder-line").is_none()
    {
        return Err("Confirming Reminder WhenPicker must attach remind_at to Composer".to_string());
    }

    rt.try_click("composer-send-later-btn")
        .map_err(|e| format!("click composer-send-later-btn: {e}"))?;
    if !rt.state.when_picker.open || rt.find("when-picker-modal").is_none() {
        return Err("Send Later button must open WhenPicker modal".to_string());
    }
    for ch in "tomorrow 9".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.when_picker.open || rt.state.composer.is_some() || rt.find("outbox-toast").is_none()
    {
        return Err("Confirming Send Later WhenPicker must queue Outbox item".to_string());
    }
    let scheduled = rt
        .state
        .store
        .list_outbox()
        .map_err(|e| format!("list scheduled outbox in smoke: {e}"))?;
    let reminders = rt
        .state
        .store
        .list_reminders()
        .map_err(|e| format!("list reminders in smoke: {e}"))?;
    if scheduled.len() != 1
        || scheduled[0].message.remind_at.is_none()
        || scheduled[0].send_at <= scheduled[0].created_at + 60_000
        || reminders.len() != 1
    {
        return Err(
            "Send Later with Reminder did not persist outbox + reminder in SQLite".to_string(),
        );
    }
    // Undo Send Later and clear draft so smoke state stays clean.
    rt.try_click("outbox-undo-btn")
        .map_err(|e| format!("undo Send Later in smoke: {e}"))?;
    rt.try_click("composer-reminder-clear-btn")
        .map_err(|e| format!("clear reminder in smoke: {e}"))?;
    if rt
        .state
        .composer
        .as_ref()
        .and_then(|c| c.remind_at)
        .is_some()
    {
        return Err("clearing Reminder button must remove remind_at".to_string());
    }

    send_key(&mut rt, Key::Escape);
    if rt.state.composer.is_some() {
        return Err("Escape must close Composer".to_string());
    }

    // Exercise `h` Snooze WhenPicker -> Snoozed Split -> Shift-U Unsnooze back to Inbox.
    if rt.state.active_split_id != "inbox" {
        rt.try_click("split-tab-inbox")
            .map_err(|e| format!("switch to inbox split for snooze smoke: {e}"))?;
    }
    let before_snooze_len = rt.state.rows.len();
    let snoozed_key = rt
        .state
        .selected_row()
        .ok_or_else(|| "expected selected row for snooze smoke".to_string())?
        .key
        .clone();
    send_text(&mut rt, "h");
    if !rt.state.when_picker.open || rt.find("when-picker-modal").is_none() {
        return Err("pressing 'h' must open Snooze WhenPicker modal".to_string());
    }
    for ch in "tomorrow 9".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    if rt.state.when_picker.open || rt.state.rows.len() != before_snooze_len - 1 {
        return Err("confirming Snooze WhenPicker must move Thread out of Inbox".to_string());
    }
    if rt
        .state
        .store
        .next_snooze_wake_at()
        .map_err(|e| format!("next_snooze_wake_at in smoke: {e}"))?
        .is_none()
    {
        return Err("Snooze did not persist in snoozes table".to_string());
    }
    if rt.find("split-tab-snoozed").is_some() {
        rt.try_click("split-tab-snoozed")
            .map_err(|e| format!("click split-tab-snoozed: {e}"))?;
    } else {
        rt.try_click("split-more-btn")
            .map_err(|e| format!("open split-more-btn for snoozed: {e}"))?;
        rt.try_click("split-more-item-snoozed")
            .map_err(|e| format!("click split-more-item-snoozed: {e}"))?;
    }
    if rt.state.rows.len() != 1 || rt.state.rows[0].key != snoozed_key {
        return Err("Snoozed Split must contain the snoozed Thread".to_string());
    }
    send_shift_text(&mut rt, "U");
    if !rt.state.rows.is_empty()
        || rt
            .state
            .store
            .next_snooze_wake_at()
            .map_err(|e| format!("next_snooze_wake_at after unsnooze: {e}"))?
            .is_some()
    {
        return Err("Shift-U must unsnooze Thread and clear snoozes table".to_string());
    }
    rt.try_click("split-tab-inbox")
        .map_err(|e| format!("return to inbox split after unsnooze: {e}"))?;
    if rt.state.rows.len() != before_snooze_len || rt.state.rows[0].key != snoozed_key {
        return Err("Unsnoozed Thread must return to top of Inbox".to_string());
    }

    // Verify Escape saved the undone draft, Command Palette reopens it, attachments via picker +
    // drag-and-drop + removal work, debounced autosave persists edits, and Discard removes draft.
    let saved_drafts = rt
        .state
        .store
        .list_drafts()
        .map_err(|e| format!("list drafts in smoke: {e}"))?;
    if saved_drafts.len() != 1 || saved_drafts[0].subject != "Smoke Subject" {
        return Err(format!(
            "expected 1 saved draft ('Smoke Subject') after Escape, got {saved_drafts:?}"
        ));
    }
    let smoke_draft_id = saved_drafts[0].id;
    send_cmd(&mut rt, 'p');
    for ch in "Smoke Subject".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click(&format!("palette-item-draft:{smoke_draft_id}"))
        .map_err(|e| format!("click draft item in palette: {e}"))?;
    if rt.state.composer.as_ref().and_then(|c| c.draft_id) != Some(smoke_draft_id) {
        return Err("reopening draft from palette did not set composer.draft_id".to_string());
    }

    // Attach via picker button, then attach via Rune drag-and-drop, then remove first attachment.
    rt.try_click("composer-attach-btn")
        .map_err(|e| format!("click composer-attach-btn: {e}"))?;
    let drop_pt = rt
        .find("composer-modal")
        .ok_or_else(|| "missing composer-modal for drop".to_string())?;
    rt.drop_files(vec![smoke_drop_path.clone()], Some(drop_pt));
    rt.frame(1.0 / 60.0);
    if rt.state.composer.as_ref().map(|c| c.attachments.len()) != Some(2) {
        return Err("expected 2 attachments after picker + drag-and-drop in smoke".to_string());
    }
    rt.try_click("composer-attachment-remove-0")
        .map_err(|e| format!("remove first attachment: {e}"))?;

    // Advance past 800ms debounce so attachment change autosaves to SQLite.
    rt.frame(0.9);
    let updated_draft = rt
        .state
        .store
        .get_draft(smoke_draft_id)
        .map_err(|e| format!("get autosaved draft: {e}"))?
        .ok_or_else(|| "missing autosaved draft".to_string())?;
    if updated_draft.attachments.len() != 1
        || updated_draft.attachments[0].filename != "smoke-dropped.png"
    {
        return Err("debounced draft autosave did not persist remaining attachment".to_string());
    }

    // Send with attachment -> Outbox carries the attachment and draft is cleaned up.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    let outbox_att = rt
        .state
        .store
        .list_outbox()
        .map_err(|e| format!("list outbox with attachment: {e}"))?;
    if outbox_att.len() != 1 || outbox_att[0].message.attachments.len() != 1 {
        return Err("Outbox item missing attachment after Composer send".to_string());
    }
    if !rt
        .state
        .store
        .list_drafts()
        .map_err(|e| format!("list drafts after send: {e}"))?
        .is_empty()
    {
        return Err("sending draft must remove it from local drafts".to_string());
    }
    rt.try_click("outbox-undo-btn")
        .map_err(|e| format!("undo outbox send in smoke: {e}"))?;
    rt.try_click("composer-discard-btn")
        .map_err(|e| format!("discard composer draft in smoke: {e}"))?;
    if rt.state.composer.is_some()
        || !rt
            .state
            .store
            .list_drafts()
            .map_err(|e| format!("list drafts after discard: {e}"))?
            .is_empty()
    {
        return Err("Discard button must close Composer and delete local draft".to_string());
    }

    // Contacts autocomplete on To chips: "gra" -> Tab inserts Grace Hopper chip; Backspace removes it.
    send_text(&mut rt, "c");
    rt.try_click("composer-to")
        .map_err(|e| format!("focus composer-to for autocomplete: {e}"))?;
    for ch in "gra".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    if rt.find("composer-suggestions").is_none() || rt.find("composer-suggestion-0").is_none() {
        return Err("typing 'gra' in To must show SQLite contact suggestions".to_string());
    }
    send_key(&mut rt, Key::Tab);
    if rt
        .state
        .composer
        .as_ref()
        .and_then(|c| c.to.chips.first())
        .map(|a| a.address.as_str())
        != Some("grace@example.com")
        || rt.find("composer-to-chip-0").is_none()
    {
        return Err("Tab on contact suggestion must insert Grace Hopper address chip".to_string());
    }
    send_key(&mut rt, Key::Backspace);
    if !rt
        .state
        .composer
        .as_ref()
        .is_some_and(|c| c.to.chips.is_empty())
    {
        return Err("Backspace on empty address input must remove the last chip".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Snippets live-reload from snippets.json via ConfigWatcher + Settings Mail tab + Composer expansion.
    #[cfg(target_os = "macos")]
    let _smoke_watcher = {
        let watch_events: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let watch_cb = Arc::clone(&watch_events);
        let watcher = ConfigWatcher::start(&tmp.dir, DEFAULT_DEBOUNCE, move |batch| {
            if let Ok(mut g) = watch_cb.lock() {
                g.extend(batch);
            }
        })
        .map_err(|e| format!("start smoke ConfigWatcher: {e}"))?;
        std::fs::write(&snippets_path, r#"{"thanks":"Thanks so much!"}"#)
            .map_err(|e| format!("write smoke snippets.json: {e}"))?;
        let watch_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < watch_deadline {
            let batch: Vec<WatchEvent> = watch_events
                .lock()
                .map(|mut g| g.drain(..).collect())
                .unwrap_or_default();
            if !batch.is_empty() {
                rt.state.apply_watch_events(&batch, None);
                rt.frame(1.0 / 60.0);
            }
            if rt.state.snippets.iter().any(|s| s.trigger == "thanks") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !rt.state.snippets.iter().any(|s| s.trigger == "thanks") {
            return Err(
                "ConfigWatcher did not live-reload snippets.json into NormieApp".to_string(),
            );
        }
        watcher
    };
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::write(&snippets_path, r#"{"thanks":"Thanks so much!"}"#)
            .map_err(|e| format!("write smoke snippets.json: {e}"))?;
        rt.state.reload_snippets_from_path(&snippets_path);
        rt.frame(1.0 / 60.0);
    }

    // Create a second snippet in Settings -> Mail -> Snippets.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings for Snippets: {e}"))?;
    rt.try_click("settings-tab-mail")
        .map_err(|e| format!("open Mail settings tab: {e}"))?;
    if rt.find("snippet-row-thanks").is_none() {
        return Err("live-reloaded snippet missing from Settings Mail tab".to_string());
    }
    rt.try_click("snippet-form-trigger")
        .map_err(|e| format!("focus snippet-form-trigger: {e}"))?;
    for ch in "sig".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("snippet-form-name")
        .map_err(|e| format!("focus snippet-form-name: {e}"))?;
    for ch in "Signature".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("snippet-form-text")
        .map_err(|e| format!("focus snippet-form-text: {e}"))?;
    for ch in " — Normie".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("snippet-form-save")
        .map_err(|e| format!("save snippet in Settings: {e}"))?;
    if rt.find("snippet-row-sig").is_none() {
        return Err("created 'sig' snippet missing from Settings list".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Expand ';thanks' via Tab and insert 'sig' via Composer Snippet picker.
    send_text(&mut rt, "c");
    rt.try_click("composer-body")
        .map_err(|e| format!("focus composer-body for snippets: {e}"))?;
    for ch in "Great work. ;thanks".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Tab);
    if rt.state.composer.as_ref().map(|c| c.body.text.as_str())
        != Some("Great work. Thanks so much!")
    {
        return Err("';thanks' + Tab did not expand snippet in Composer body".to_string());
    }
    rt.try_click("composer-snippets-btn")
        .map_err(|e| format!("open composer snippet picker: {e}"))?;
    rt.try_click("composer-snippet-item-sig")
        .map_err(|e| format!("pick 'sig' snippet in Composer: {e}"))?;
    if rt.state.composer.as_ref().map(|c| c.body.text.as_str())
        != Some("Great work. Thanks so much! — Normie")
    {
        return Err("Composer snippet picker did not insert snippet at cursor".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Exercise Settings -> Accounts multi-Identity management and Reply (r), Reply All (a), Forward (f)
    // with automatic secondary Identity selection and Composer Identity switcher.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings for Identities: {e}"))?;
    rt.try_click("settings-tab-accounts")
        .map_err(|e| format!("open Accounts settings tab: {e}"))?;
    rt.try_click("account-identities-btn-fake:work@acme.com")
        .map_err(|e| format!("open Identities editor for work account: {e}"))?;
    rt.try_click("identity-add-btn")
        .map_err(|e| format!("add second identity row: {e}"))?;
    if let Some(ed) = rt.state.identity_editor.as_mut() {
        ed.rows[1].name = rune::TextEdit::new("Work Alias");
        ed.rows[1].address = rune::TextEdit::new("alias@acme.com");
    }
    rt.frame(1.0 / 60.0);
    rt.try_click("identity-save-btn")
        .map_err(|e| format!("save Identities: {e}"))?;
    if rt.find("identity-editor").is_some() {
        return Err("saving valid Identities must close identity-editor".to_string());
    }
    let saved_accounts =
        read_accounts_file(&accounts_path).map_err(|e| format!("read accounts.json: {e}"))?;
    if saved_accounts.len() != 1
        || saved_accounts[0]
            .identities
            .as_ref()
            .is_none_or(|ids| ids.len() != 2 || ids[1].address != "alias@acme.com")
    {
        return Err("accounts.json did not persist secondary Identity".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Filter to Account 2 (work@acme.com), where row 0 is 'w-1' addressed To: alias@acme.com.
    send_text(&mut rt, "2");
    if rt.state.rows.first().map(|r| r.thread_key.as_str()) != Some("w-1") {
        return Err("expected w-1 as first row for Account 2 in smoke".to_string());
    }
    // Reply ('r') -> auto-selects secondary Identity alias@acme.com, populates Reply-To & threading headers.
    send_text(&mut rt, "r");
    {
        let c = rt
            .state
            .composer
            .as_ref()
            .ok_or_else(|| "pressing 'r' must open Reply Composer".to_string())?;
        if c.title != "Reply"
            || c.from.address != "alias@acme.com"
            || c.to.formatted() != "CEO Office <ceo-replies@acme.com>"
            || c.subject.text != "Re: Board update"
            || c.in_reply_to.as_deref() != Some("<board-1@acme.com>")
            || c.references.as_deref()
                != Some(
                    [
                        "<board-0@acme.com>".to_string(),
                        "<board-1@acme.com>".to_string(),
                    ]
                    .as_slice(),
                )
        {
            return Err(format!("Reply context mismatch in smoke: {c:?}"));
        }
    }
    // Composer Identity switcher switches From manually.
    rt.try_click("composer-from-btn")
        .map_err(|e| format!("open Composer Identity switcher: {e}"))?;
    rt.try_click("composer-identity-option-1")
        .map_err(|e| format!("pick primary work Identity: {e}"))?;
    if rt
        .state
        .composer
        .as_ref()
        .is_none_or(|c| c.from.address != "work@acme.com")
    {
        return Err("Composer Identity switcher did not switch From address".to_string());
    }
    send_key(&mut rt, Key::Escape);

    // Reply All ('a') -> includes Partner and Legal while excluding both owned Identities (work@ & alias@).
    send_text(&mut rt, "a");
    {
        let c = rt
            .state
            .composer
            .as_ref()
            .ok_or_else(|| "pressing 'a' must open Reply All Composer".to_string())?;
        if c.title != "Reply All"
            || c.from.address != "alias@acme.com"
            || c.to.formatted() != "CEO Office <ceo-replies@acme.com>, Partner <partner@acme.com>"
            || c.cc.formatted() != "Legal <legal@acme.com>"
        {
            return Err(format!("Reply All context mismatch in smoke: {c:?}"));
        }
    }
    send_key(&mut rt, Key::Escape);

    // Forward ('f') from Reader -> blank recipients, Fwd: subject, forwarded block, no threading headers.
    send_key(&mut rt, Key::Enter);
    if rt.state.reader.is_none() {
        return Err("Enter must open w-1 in Reader".to_string());
    }
    send_text(&mut rt, "f");
    {
        let c =
            rt.state.composer.as_ref().ok_or_else(|| {
                "pressing 'f' inside Reader must open Forward Composer".to_string()
            })?;
        if c.title != "Forward"
            || !c.to.formatted().is_empty()
            || !c.cc.formatted().is_empty()
            || c.subject.text != "Fwd: Board update"
            || c.in_reply_to.is_some()
            || c.references.is_some()
            || !c
                .body
                .text
                .contains("---------- Forwarded message ---------")
            || !c.body.text.contains("Please review the Q4 board deck.")
        {
            return Err(format!("Forward context mismatch in smoke: {c:?}"));
        }
    }
    send_key(&mut rt, Key::Escape);
    send_key(&mut rt, Key::Escape); // close Reader
    send_text(&mut rt, "0"); // restore All Accounts filter
    let persisted_split_accounts = rt.state.split_accounts();

    // Drop Runtime (and its Store) so we can verify persistence on a fresh open + --tree / --script run.
    #[cfg(target_os = "macos")]
    drop(_smoke_watcher);
    drop(rt);

    let persisted_snippets = load_snippets_file(&snippets_path);
    if persisted_snippets.snippets.len() != 2 {
        return Err(
            "snippets.json did not persist both live-reloaded and UI-created snippets".to_string(),
        );
    }

    let persisted_splits = load_splits_file(&splits_path, &persisted_split_accounts);
    if !persisted_splits.splits.iter().any(|s| s.id == "receipts") {
        return Err("splits.json did not persist newly created 'receipts' Split".to_string());
    }

    let persisted_settings = load_settings_or_default(&settings_path);
    if persisted_settings.theme != "dracula" || persisted_settings.color_mode != ColorMode::Light {
        return Err(format!(
            "settings.json did not persist theme/color_mode across restart: {persisted_settings:?}"
        ));
    }

    let reopened = Store::open(&tmp.db).map_err(|e| format!("reopen smoke store: {e}"))?;
    let persisted = reopened
        .unified_inbox(100)
        .map_err(|e| format!("query reopened store: {e}"))?;
    if persisted
        .iter()
        .any(|r| r.account_id == second_account_id && r.thread_key == second_thread_key)
    {
        return Err("Done thread was not persisted as archived in SQLite".to_string());
    }

    // Exercise Rune's full headless CLI pipeline (`App::try_run` with `--script` + `--tree` + native menus)
    // in debug/tooling builds; release binaries intentionally omit Rune agent tooling (`--script`/`--tree`),
    // so verify reopened UI + native menus directly via `headless_runtime`.
    #[cfg(all(target_os = "macos", any(debug_assertions, feature = "tooling")))]
    {
        let tree_path = tmp.dir.join("tree.json");
        let tree_arg = tree_path
            .to_str()
            .ok_or_else(|| "non-utf8 temp path".to_string())?
            .to_string();
        let script_path = tmp.dir.join("script.json");
        std::fs::write(
            &script_path,
            serde_json::to_string(&json!([
                {"t": 0.02, "menu": "palette.open"}
            ]))
            .map_err(|e| format!("serialize smoke script: {e}"))?,
        )
        .map_err(|e| format!("write smoke script: {e}"))?;
        let script_arg = script_path
            .to_str()
            .ok_or_else(|| "non-utf8 script path".to_string())?
            .to_string();

        let actions = merge_keymap(DEFAULT_ACTIONS, None).actions;
        let app = App::new(app_spec(placeholder_init));
        let handle = app.handle();
        configure_app_menus(app, &actions)
            .init(move || {
                NormieApp::with_config(
                    reopened,
                    Vec::new(),
                    persisted_settings.appearance,
                    persisted_settings.color_mode,
                    persisted_settings.theme,
                    Some(settings_path),
                    themes_dir,
                )
                .expect("load NormieApp for --tree")
                .with_app_handle(handle)
            })
            .args([
                "--script".to_string(),
                script_arg,
                "--tree".to_string(),
                tree_arg,
                "--scale".to_string(),
                "1".to_string(),
            ])
            .try_run()?;

        let tree_json =
            std::fs::read_to_string(&tree_path).map_err(|e| format!("read tree.json: {e}"))?;
        if !tree_json.contains("top-bar")
            || !tree_json.contains("inbox-scroll")
            || !tree_json.contains("palette-modal")
        {
            return Err(
                "tree.json missing expected Unified Inbox or Command Palette nodes".to_string(),
            );
        }
    }

    #[cfg(not(all(target_os = "macos", any(debug_assertions, feature = "tooling"))))]
    {
        let app = App::new(app_spec(placeholder_init));
        let handle = app.handle();
        #[cfg(target_os = "macos")]
        let app = {
            let actions = merge_keymap(DEFAULT_ACTIONS, None).actions;
            configure_app_menus(app, &actions)
        };
        let mut reopened_rt = app
            .init(move || {
                NormieApp::with_config(
                    reopened,
                    Vec::new(),
                    persisted_settings.appearance,
                    persisted_settings.color_mode,
                    persisted_settings.theme,
                    Some(settings_path),
                    themes_dir,
                )
                .expect("load NormieApp for release smoke")
                .with_app_handle(handle)
            })
            .headless_runtime((1280.0, 820.0), Env::new(false, 1.0));

        reopened_rt.frame(1.0 / 60.0);
        if reopened_rt.find("top-bar").is_none() || reopened_rt.find("inbox-scroll").is_none() {
            return Err(
                "reopened release smoke runtime missing expected top-bar or inbox-scroll nodes"
                    .to_string(),
            );
        }
        send_cmd(&mut reopened_rt, 'k');
        if !reopened_rt.state.palette.open || reopened_rt.find("palette-modal").is_none() {
            return Err(
                "reopened release smoke runtime failed to open Command Palette".to_string(),
            );
        }
    }

    verify_account_onboarding_and_removal_smoke()?;
    verify_desktop_shell_smoke()?;
    verify_mobile_inbox_smoke()?;
    verify_mobile_accounts_and_sync_smoke()?;
    verify_mobile_reader_smoke()?;
    verify_mobile_composer_and_undo_send_smoke()?;
    verify_mobile_composer_attachments_smoke()?;
    verify_mobile_search_and_labels_smoke()?;
    verify_mobile_send_later_and_reminder_smoke()?;
    verify_mobile_settings_smoke()?;
    verify_iphone_duo_smoke()?;

    Ok(())
}

fn verify_desktop_shell_smoke() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    build_tray_icon().map_err(|e| format!("decode bundled trayTemplate PNGs: {e}"))?;

    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open shell smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed shell smoke store: {e}"))?;
    store
        .with_writer(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO vip(address)
                 SELECT sender FROM threads WHERE sender IS NOT NULL LIMIT 1",
                [],
            )?;
            Ok(())
        })
        .map_err(|e| format!("seed vip sender in shell smoke: {e}"))?;

    #[cfg(target_os = "macos")]
    let tray_sink = Arc::new(RecordingTraySink::default());
    #[cfg(target_os = "macos")]
    let tray_sink_check = Arc::clone(&tray_sink);
    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let notify_sink_check = Arc::clone(&notify_sink);
    #[cfg(target_os = "macos")]
    let login_backend = Arc::new(MemoryLoginItemBackend::new(LoginItemStatus::Disabled));
    #[cfg(target_os = "macos")]
    let login_backend_check = Arc::clone(&login_backend);

    let settings_path = tmp.dir.join("settings.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create shell smoke themes: {e}"))?;

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            let app = NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_path),
                themes_dir,
            )
            .expect("init shell smoke NormieApp")
            .with_notification_sink(notify_sink);
            #[cfg(target_os = "macos")]
            let app = app
                .with_tray_sink(tray_sink)
                .with_login_item_backend(login_backend);
            app
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // 1. Live tray unread badge matches initial unread Inbox rows and updates on triage.
    #[cfg(target_os = "macos")]
    {
        let initial_unread = rt.state.tray_unread_count();
        if initial_unread == 0 {
            return Err("expected non-zero unread count in shell smoke".to_string());
        }
        if tray_sink_check.latest_title() != initial_unread.to_string() {
            return Err(format!(
                "tray badge mismatch: expected {}, got {:?}",
                initial_unread,
                tray_sink_check.latest_title()
            ));
        }
        let first_unread_idx = rt
            .state
            .rows
            .iter()
            .position(|r| r.unread)
            .ok_or_else(|| "expected an unread row in shell smoke".to_string())?;
        rt.state.select_index(first_unread_idx, None);
        rt.state.mark_selected_done(None);
        rt.frame(1.0 / 60.0);
        if tray_sink_check.latest_title() != (initial_unread - 1).to_string() {
            return Err(format!(
                "tray badge did not decrement after marking unread thread Done: got {:?}",
                tray_sink_check.latest_title()
            ));
        }
    }

    // 2. Notification routing for notifying Split + click opening the target Thread.
    let important_row = rt
        .state
        .all_rows
        .iter()
        .find(|r| rt.state.splits.iter().any(|s| s.notify && s.matches(r)))
        .cloned()
        .ok_or_else(|| "expected a row matching a notifying Split in shell smoke".to_string())?;
    let emitted = rt
        .state
        .on_arrived_threads(std::slice::from_ref(&important_row.key));
    if emitted != 1 || notify_sink_check.posted().len() != 1 {
        return Err(format!(
            "expected 1 notification for notifying Split row, got emitted={emitted}, posted={}",
            notify_sink_check.posted().len()
        ));
    }
    rt.state.on_window_closed();
    if !rt.state.window_hidden {
        return Err("on_window_closed must mark window_hidden".to_string());
    }
    if !rt.state.on_notification_clicked(&important_row.key, None) {
        return Err("on_notification_clicked failed to open target Thread".to_string());
    }
    if rt.state.window_hidden {
        return Err("on_notification_clicked must restore window_hidden = false".to_string());
    }
    if rt.state.reader.as_ref().map(|r| r.key.as_str()) != Some(important_row.key.as_str()) {
        return Err("on_notification_clicked did not open target Thread in Reader".to_string());
    }
    rt.state.close_reader(None);
    rt.frame(1.0 / 60.0);

    // 3. Settings General Launch at Login toggle.
    #[cfg(target_os = "macos")]
    {
        rt.try_click("settings-open-btn")
            .map_err(|e| format!("open settings in shell smoke: {e}"))?;
        rt.try_click("settings-tab-general")
            .map_err(|e| format!("open General tab in shell smoke: {e}"))?;
        rt.try_click("settings-launch-at-login")
            .map_err(|e| format!("toggle Launch at login ON in shell smoke: {e}"))?;
        if rt.state.login_item_status != LoginItemStatus::Enabled
            || login_backend_check.current_status() != LoginItemStatus::Enabled
        {
            return Err("Launch at login toggle did not enable SMAppService backend".to_string());
        }
        rt.try_click("settings-launch-at-login")
            .map_err(|e| format!("toggle Launch at login OFF in shell smoke: {e}"))?;
        if rt.state.login_item_status != LoginItemStatus::Disabled
            || login_backend_check.current_status() != LoginItemStatus::Disabled
        {
            return Err("Launch at login toggle did not disable SMAppService backend".to_string());
        }
    }

    Ok(())
}

fn start_smoke_mock_smtp(
    expected_user: &str,
    expected_pass: &str,
) -> Result<(u16, Arc<AtomicBool>), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind smoke smtp: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("smoke smtp addr: {e}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("nonblocking smoke smtp: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let user = expected_user.to_string();
    let pass = expected_pass.to_string();

    thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let u = user.clone();
                    let p = pass.clone();
                    thread::spawn(move || {
                        let Ok(mut writer) = stream.try_clone() else {
                            return;
                        };
                        let mut reader = BufReader::new(stream);
                        let _ = writer.write_all(b"220 smoke.smtp.local ESMTP\r\n");
                        let _ = writer.flush();
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let trimmed = line.trim();
                            let upper = trimmed.to_ascii_uppercase();
                            if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                                let _ =
                                    writer.write_all(b"250-smoke.smtp.local\r\n250 AUTH PLAIN\r\n");
                            } else if upper.starts_with("AUTH PLAIN ") {
                                let b64 = trimmed["AUTH PLAIN ".len()..].trim();
                                let decoded = base64_decode_plain(b64);
                                let parts: Vec<&[u8]> = decoded.split(|&b| b == 0).collect();
                                let ok = parts.len() >= 3
                                    && parts[1] == u.as_bytes()
                                    && parts[2] == p.as_bytes();
                                if ok {
                                    let _ = writer.write_all(b"235 2.7.0 OK\r\n");
                                } else {
                                    let _ = writer.write_all(b"535 5.7.8 Invalid credentials\r\n");
                                }
                            } else if upper == "QUIT" {
                                let _ = writer.write_all(b"221 Bye\r\n");
                                let _ = writer.flush();
                                break;
                            } else {
                                let _ = writer.write_all(b"250 OK\r\n");
                            }
                            let _ = writer.flush();
                        }
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    Ok((port, stop))
}

fn base64_decode_plain(input: &str) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut val = 0u32;
    let mut valb = -8i32;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let Some(pos) = TABLE.iter().position(|&c| c == b) else {
            continue;
        };
        val = (val << 6) + (pos as u32);
        valb += 6;
        if valb >= 0 {
            out.push(((val >> valb) & 0xFF) as u8);
            valb -= 8;
        }
    }
    out
}

fn verify_account_onboarding_and_removal_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let rt_tokio = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .map_err(|e| format!("smoke account tokio rt: {e}"))?,
    );

    let mut imap_state = MockImapState::icloud();
    imap_state.expected_user = Some("smoke@example.com".to_string());
    imap_state.expected_password = Some("smoke-pass".to_string());
    let imap = rt_tokio
        .block_on(MockImapServer::start_with_state(imap_state))
        .map_err(|e| format!("start smoke mock imap: {e}"))?;
    let (smtp_port, smtp_stop) = start_smoke_mock_smtp("smoke@example.com", "smoke-pass")?;

    let store = Store::open(&tmp.db).map_err(|e| format!("open smoke account store: {e}"))?;
    let cred_store: Arc<dyn CredentialStore> = Arc::new(RuneCredentialStore::memory());
    let mgr = AccountManager::new(&tmp.dir, Arc::clone(&cred_store), store.clone())
        .map_err(|e| format!("init AccountManager: {e}"))?;

    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create themes dir: {e}"))?;
    let settings_path = tmp.dir.join("settings.json");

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
            .expect("init smoke NormieApp for accounts")
            .with_credential_store(cred_store.clone())
            .with_account_manager(mgr)
            .with_sync_runtime(Arc::clone(&rt_tokio))
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open settings for accounts smoke: {e}"))?;
    rt.try_click("settings-tab-accounts")
        .map_err(|e| format!("open accounts tab: {e}"))?;
    if rt.find("settings-accounts-empty").is_none() {
        return Err("expected empty Accounts note before onboarding".to_string());
    }

    rt.try_click("settings-add-imap")
        .map_err(|e| format!("open Add IMAP Account modal: {e}"))?;
    if rt.find("add-account-modal").is_none() {
        return Err("add-account-modal did not open".to_string());
    }
    rt.try_click("add-account-mode-gmail")
        .map_err(|e| format!("switch Add Account modal to Gmail tab: {e}"))?;
    rt.try_click("add-account-mode-icloud")
        .map_err(|e| format!("switch Add Account modal to iCloud tab: {e}"))?;
    rt.try_click("add-account-mode-imap")
        .map_err(|e| format!("switch Add Account modal back to IMAP tab: {e}"))?;

    rt.try_click("add-account-email")
        .map_err(|e| format!("focus add-account-email: {e}"))?;
    for ch in "smoke@example.com".chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-password")
        .map_err(|e| format!("focus add-account-password: {e}"))?;
    for ch in "smoke-pass".chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-imap-host")
        .map_err(|e| format!("focus add-account-imap-host: {e}"))?;
    for ch in "127.0.0.1".chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-imap-port")
        .map_err(|e| format!("focus add-account-imap-port: {e}"))?;
    for _ in 0..5 {
        send_key(&mut rt, Key::Backspace);
    }
    for ch in imap.port().to_string().chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-imap-sec-none")
        .map_err(|e| format!("select IMAP None security: {e}"))?;

    rt.try_click("add-account-smtp-host")
        .map_err(|e| format!("focus add-account-smtp-host: {e}"))?;
    for ch in "127.0.0.1".chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-smtp-port")
        .map_err(|e| format!("focus add-account-smtp-port: {e}"))?;
    for _ in 0..5 {
        send_key(&mut rt, Key::Backspace);
    }
    for ch in smtp_port.to_string().chars() {
        let s = ch.to_string();
        send_text(&mut rt, &s);
    }
    rt.try_click("add-account-smtp-sec-none")
        .map_err(|e| format!("select SMTP None security: {e}"))?;

    rt.try_click("add-account-submit")
        .map_err(|e| format!("submit Add Account form: {e}"))?;

    let acct_id = "imap:smoke@example.com@127.0.0.1";
    if rt.state.add_account.open {
        return Err(format!(
            "Add Account modal stayed open after valid submit: {:?}",
            rt.state.add_account.error
        ));
    }
    if !rt
        .state
        .accounts
        .iter()
        .any(|a| a.id == acct_id && a.status == AccountStatus::Connected)
    {
        return Err("onboarded Account missing from NormieApp state".to_string());
    }
    if rt.find(&format!("settings-account-{acct_id}")).is_none() {
        return Err("onboarded Account row missing in Settings -> Accounts".to_string());
    }

    rt.try_click(&format!("settings-account-remove-{acct_id}"))
        .map_err(|e| format!("click Remove on Account row: {e}"))?;
    rt.try_click(&format!("settings-account-remove-confirm-{acct_id}"))
        .map_err(|e| format!("confirm Remove forever on Account row: {e}"))?;

    if !rt.state.accounts.is_empty() || rt.find("settings-accounts-empty").is_none() {
        return Err("removed Account still present in Settings -> Accounts".to_string());
    }
    let persisted = read_accounts_file(&accounts_file_path(&tmp.dir))
        .map_err(|e| format!("read accounts.json after removal: {e}"))?;
    if !persisted.is_empty() {
        return Err("accounts.json still contains removed Account".to_string());
    }

    smtp_stop.store(true, Ordering::Relaxed);
    Ok(())
}

fn mobile_touch_swipe(
    rt: &mut rune::Runtime<NormieApp>,
    id: u64,
    start: (f32, f32),
    end: (f32, f32),
    t0: f64,
) {
    rt.touch(id, TouchPhase::Started, start.0, start.1, t0);
    rt.frame(1.0 / 60.0);
    let mid_x = start.0 + (end.0 - start.0) * 0.5;
    let mid_y = start.1 + (end.1 - start.1) * 0.5;
    rt.touch(id, TouchPhase::Moved, mid_x, mid_y, t0 + 0.02);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Moved, end.0, end.1, t0 + 0.04);
    rt.frame(1.0 / 60.0);
    rt.touch(id, TouchPhase::Ended, end.0, end.1, t0 + 0.06);
    rt.frame(1.0 / 60.0);
}

/// Verifies the `Unified Inbox` and `Splits` mobile navigation at iPhone 393×852 @3x
/// dimensions: safe areas, >=44 pt touch targets, Split pill tap & horizontal swipe,
/// pull-to-refresh foreground sync, and status-bar scroll-to-top.
pub fn verify_mobile_inbox_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open mobile smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed mobile smoke store: {e}"))?;

    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile smoke NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    if rt.state.rows.len() < 10 {
        return Err(format!(
            "expected >= 10 seeded fake threads on mobile, got {}",
            rt.state.rows.len()
        ));
    }

    if rt.find("top-bar").is_none()
        || rt.find("inbox-scroll").is_none()
        || rt.find("inbox-rows").is_none()
    {
        return Err("missing top-bar, inbox-scroll, or inbox-rows at 393x852".to_string());
    }

    if rt.find("split-more-btn").is_some() {
        return Err("mobile Split pill strip should not collapse into split-more-btn".to_string());
    }

    for key in [
        "split-tab-inbox",
        "split-tab-important",
        "tool-search-btn",
        "tool-compose-btn",
        "settings-open-btn",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for mobile target {key}"))?;
        if rect[2] < 43.9 || rect[3] < 43.9 {
            return Err(format!(
                "mobile touch target {key} smaller than 44x44 pt: {}x{}",
                rect[2], rect[3]
            ));
        }
    }

    let first = rt.state.rows[0].clone();
    let first_key = format!("row-{}-{}", first.account_id, first.thread_key);
    let (first_rect, _) = rt
        .presented(&first_key)
        .ok_or_else(|| format!("missing presented rect for first fake thread {first_key}"))?;
    if first_rect[3] < 43.9 {
        return Err(format!(
            "mobile thread row {first_key} height {} < 44 pt",
            first_rect[3]
        ));
    }
    if first_rect[1] < safe_area[0] || first_rect[1] + first_rect[3] > 852.0 - safe_area[2] {
        return Err(format!(
            "first thread row {first_key} rect {:?} violates vertical safe area [59..818]",
            first_rect
        ));
    }

    let (top_inner_rect, _) = rt
        .presented("top-bar-inner")
        .ok_or_else(|| "missing presented rect for top-bar-inner".to_string())?;
    if top_inner_rect[1] < safe_area[0] {
        return Err(format!(
            "top-bar-inner y={} overlaps top safe area {}",
            top_inner_rect[1], safe_area[0]
        ));
    }

    let (scroll_rect, _) = rt
        .presented("inbox-scroll")
        .ok_or_else(|| "missing presented rect for inbox-scroll".to_string())?;
    if scroll_rect[1] + scroll_rect[3] > 852.0 - safe_area[2] {
        return Err(format!(
            "inbox-scroll bottom={} overlaps bottom safe area {}",
            scroll_rect[1] + scroll_rect[3],
            852.0 - safe_area[2]
        ));
    }

    // 1. Tap Split pill to switch to Newsletters and back to Inbox.
    let _ = rt.take_haptics();
    rt.try_click("split-tab-newsletters")
        .map_err(|e| format!("tap mobile split-tab-newsletters: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.active_split_id != "newsletters" {
        return Err(format!(
            "expected newsletters split after tap, got {}",
            rt.state.active_split_id
        ));
    }
    if !rt.take_haptics().contains(&Haptic::Selection) {
        return Err("expected selection haptic on Split pill tap".to_string());
    }
    let (strip_rect, _) = rt
        .presented("split-room")
        .ok_or_else(|| "missing presented rect for split-room".to_string())?;
    let strip_y = strip_rect[1] + strip_rect[3] * 0.5;
    mobile_touch_swipe(&mut rt, 10, (60.0, strip_y), (320.0, strip_y), 0.05);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    rt.try_click("split-tab-inbox")
        .map_err(|e| format!("tap mobile split-tab-inbox: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.active_split_id != "inbox" {
        return Err("failed to return to inbox split via pill tap".to_string());
    }

    // 2. Horizontal swipe on top-bar-inner switches Splits and back.
    let top_y = top_inner_rect[1] + top_inner_rect[3] * 0.5;
    mobile_touch_swipe(&mut rt, 1, (240.0, top_y), (80.0, top_y), 0.1);
    if rt.state.active_split_id != "important" {
        return Err(format!(
            "horizontal swipe left on top-bar-inner should switch to important, got {}",
            rt.state.active_split_id
        ));
    }
    mobile_touch_swipe(&mut rt, 2, (80.0, top_y), (260.0, top_y), 0.3);
    if rt.state.active_split_id != "inbox" {
        return Err(format!(
            "horizontal swipe right on top-bar-inner should return to inbox, got {}",
            rt.state.active_split_id
        ));
    }

    // 3. Pull-to-refresh triggers foreground sync and shows/collapses refresh indicator.
    let sync_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = sync_calls.clone();
    rt.state.sync_requester = Some(std::sync::Arc::new(move || {
        calls_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        vec!["fake:me@example.com".to_string()]
    }));
    let (ind_rest, ind_rest_op) = rt
        .presented("pull-refresh-indicator")
        .ok_or_else(|| "missing pull-refresh-indicator at rest".to_string())?;
    if ind_rest[3] > 0.5 || ind_rest_op > 0.01 {
        return Err(format!(
            "pull-refresh-indicator was visible at rest (h={}, op={ind_rest_op})",
            ind_rest[3]
        ));
    }
    let _ = rt.take_haptics();
    let pull_start_y = scroll_rect[1] + 60.0;
    rt.touch(3, TouchPhase::Started, 196.0, pull_start_y, 0.5);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let y = pull_start_y + 130.0 * (step as f32 / 6.0);
        rt.touch(3, TouchPhase::Moved, 196.0, y, 0.5 + 0.02 * step as f64);
        rt.frame(1.0 / 60.0);
    }
    rt.frame(1.0 / 60.0);
    let (ind_rect, _) = rt
        .presented("pull-refresh-indicator")
        .ok_or_else(|| "missing pull-refresh-indicator while pulling".to_string())?;
    if ind_rect[3] < 20.0 {
        return Err(format!(
            "pull-refresh-indicator did not expand during pull (h={})",
            ind_rect[3]
        ));
    }
    let (spin_rect, _) = rt
        .presented("pull-refresh-spinner")
        .ok_or_else(|| "missing pull-refresh-spinner while pulling".to_string())?;
    if spin_rect[2] < 15.0 || spin_rect[3] < 15.0 {
        return Err(format!(
            "pull-refresh-spinner did not lay out during pull ({spin_rect:?})"
        ));
    }
    let (lbl_rect, _) = rt
        .presented("pull-refresh-label")
        .ok_or_else(|| "missing pull-refresh-label while pulling".to_string())?;
    if lbl_rect[2] <= 20.0 {
        return Err(format!(
            "pull-refresh-label had collapsed width during pull ({lbl_rect:?})"
        ));
    }
    rt.touch(3, TouchPhase::Ended, 196.0, pull_start_y + 130.0, 0.66);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    if sync_calls.load(std::sync::atomic::Ordering::Relaxed) != 1
        || !matches!(rt.state.mail_check, MailCheck::Checking { .. })
    {
        return Err(format!(
            "pull-to-refresh did not start foreground sync (calls={}, mail_check={:?})",
            sync_calls.load(std::sync::atomic::Ordering::Relaxed),
            rt.state.mail_check
        ));
    }
    let (lbl_checking, _) = rt
        .presented("pull-refresh-label")
        .ok_or_else(|| "missing pull-refresh-label while checking".to_string())?;
    if lbl_checking[2] <= 20.0 {
        return Err(format!(
            "pull-refresh-label had collapsed width while checking ({lbl_checking:?})"
        ));
    }
    if !rt
        .take_haptics()
        .contains(&Haptic::Impact(ImpactStrength::Light))
    {
        return Err("expected light impact haptic on pull-to-refresh".to_string());
    }
    rt.state
        .set_sync_status("fake:me@example.com", AccountSyncStatus::Idle);
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    if !matches!(
        rt.state.mail_check,
        MailCheck::Done {
            outcome: MailCheckOutcome::UpToDate,
            ..
        }
    ) {
        return Err("pull-to-refresh did not complete on Idle sync status".to_string());
    }
    let (ind_after, ind_after_op) = rt
        .presented("pull-refresh-indicator")
        .ok_or_else(|| "missing pull-refresh-indicator after completion".to_string())?;
    if ind_after[3] > 0.5 || ind_after_op > 0.01 {
        return Err(format!(
            "pull-refresh-indicator did not collapse after completion (h={}, op={ind_after_op})",
            ind_after[3]
        ));
    }

    // 4. Vertical scroll down + status-bar tap (`scroll_to_top`) restores top of list.
    mobile_touch_swipe(&mut rt, 4, (196.0, 620.0), (196.0, 220.0), 1.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    if rt
        .presented(&first_key)
        .is_some_and(|(r, _)| r[1] + r[3] > scroll_rect[1] + 1.0)
    {
        return Err("first thread row stayed at top after vertical scroll".to_string());
    }
    if !rt.scroll_to_top() {
        return Err("scroll_to_top returned false when inbox-scroll was scrolled".to_string());
    }
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let (restored_rect, _) = rt
        .presented(&first_key)
        .ok_or_else(|| "first thread row missing after scroll_to_top".to_string())?;
    if (restored_rect[1] - first_rect[1]).abs() > 1.5 {
        return Err(format!(
            "scroll_to_top did not restore first row y={} (expected {})",
            restored_rect[1], first_rect[1]
        ));
    }

    // 5. Row swipe triage: swipe right -> Done + Undo toast + Undo; swipe left -> Snooze & More menu.
    let initial_inbox_len = rt.state.rows.len();
    let swipe_row = rt.state.rows[0].clone();
    let swipe_inner = format!("inner-{}-{}", swipe_row.account_id, swipe_row.thread_key);
    let (swipe_rect, _) = rt
        .presented(&swipe_inner)
        .ok_or_else(|| format!("missing presented rect for {swipe_inner}"))?;
    let swipe_y = swipe_rect[1] + swipe_rect[3] * 0.5;

    let _ = rt.take_haptics();
    mobile_touch_swipe(&mut rt, 11, (40.0, swipe_y), (220.0, swipe_y), 2.0);
    if rt.state.rows.len() != initial_inbox_len - 1
        || rt.state.rows.iter().any(|r| r.key == swipe_row.key)
    {
        return Err("swipe right did not mark Thread Done optimistically".to_string());
    }
    let done_haptics = rt.take_haptics();
    if !done_haptics.contains(&Haptic::Impact(ImpactStrength::Light))
        || !done_haptics.contains(&Haptic::Notify(HapticOutcome::Success))
    {
        return Err(format!(
            "expected threshold + commit haptics on swipe Done, got {done_haptics:?}"
        ));
    }
    let undo_toast_id = rt
        .state
        .toasts
        .last()
        .ok_or_else(|| "missing Undo toast after swipe Done".to_string())?
        .id;
    let undo_btn_key = format!("toast-undo-{undo_toast_id}");
    let (undo_rect, _) = rt
        .presented(&undo_btn_key)
        .ok_or_else(|| format!("missing presented rect for {undo_btn_key}"))?;
    if undo_rect[2] < 43.9 || undo_rect[3] < 43.9 {
        return Err(format!(
            "mobile Undo toast button smaller than 44x44 pt: {undo_rect:?}"
        ));
    }
    rt.try_click(&undo_btn_key)
        .map_err(|e| format!("tap Undo toast button: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.rows.len() != initial_inbox_len
        || !rt.state.rows.iter().any(|r| r.key == swipe_row.key)
    {
        return Err("tapping Undo toast did not restore swiped Thread".to_string());
    }

    // Swipe left -> reveals Snooze & More (>= 44pt), Snooze preset moves Thread to Snoozed.
    let (swipe_rect2, _) = rt
        .presented(&swipe_inner)
        .ok_or_else(|| format!("missing {swipe_inner} after Undo"))?;
    let swipe_y2 = swipe_rect2[1] + swipe_rect2[3] * 0.5;
    mobile_touch_swipe(&mut rt, 12, (320.0, swipe_y2), (210.0, swipe_y2), 2.5);
    let snooze_btn = format!(
        "row-snooze-{}-{}",
        swipe_row.account_id, swipe_row.thread_key
    );
    let more_btn = format!("row-more-{}-{}", swipe_row.account_id, swipe_row.thread_key);
    for key in [&snooze_btn, &more_btn] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing left-swipe action {key}"))?;
        if rect[2] < 43.9 || rect[3] < 43.9 {
            return Err(format!("left-swipe button {key} < 44x44 pt: {rect:?}"));
        }
    }
    rt.try_click(&snooze_btn)
        .map_err(|e| format!("tap Snooze reveal button: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !rt.state.when_picker.open {
        return Err("tapping Snooze did not open WhenPicker".to_string());
    }
    rt.try_click("when-picker-choice-0")
        .map_err(|e| format!("tap Snooze preset choice: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.rows.len() != initial_inbox_len - 1
        || rt.state.rows.iter().any(|r| r.key == swipe_row.key)
    {
        return Err("picking Snooze preset did not remove Thread from Inbox".to_string());
    }

    // Swipe left -> More -> Mark Read/Unread & Label picker check.
    let next_row = rt.state.rows[0].clone();
    let next_inner = format!("inner-{}-{}", next_row.account_id, next_row.thread_key);
    let (next_rect, _) = rt
        .presented(&next_inner)
        .ok_or_else(|| format!("missing {next_inner}"))?;
    let next_y = next_rect[1] + next_rect[3] * 0.5;
    mobile_touch_swipe(&mut rt, 13, (320.0, next_y), (210.0, next_y), 3.0);
    rt.try_click(&format!(
        "row-more-{}-{}",
        next_row.account_id, next_row.thread_key
    ))
    .map_err(|e| format!("tap More button: {e}"))?;
    rt.frame(1.0 / 60.0);
    for key in [
        "swipe-more-label",
        "swipe-more-toggle-read",
        "swipe-more-delete",
        "swipe-more-cancel",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing swipe-more button {key}"))?;
        if rect[3] < 43.9 {
            return Err(format!("swipe-more button {key} height < 44pt: {rect:?}"));
        }
    }
    rt.try_click("swipe-more-label")
        .map_err(|e| format!("tap swipe-more-label: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !rt.state.label_picker.open {
        return Err("tapping More -> Label did not open LabelPicker".to_string());
    }
    rt.try_click("label-picker-item-Travel")
        .map_err(|e| format!("apply Travel label from mobile picker: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .rows
        .iter()
        .find(|r| r.key == next_row.key)
        .is_some_and(|r| r.tags.labels.iter().any(|l| l == "Travel"))
    {
        return Err("applying Label from mobile LabelPicker did not update row".to_string());
    }

    let warnings = overflow_warnings_excluding_split_measure(&rt);
    if !warnings.is_empty() {
        return Err(format!(
            "unexpected layout overflow warnings at 393x852: {warnings:?}"
        ));
    }

    Ok(())
}

/// Verifies mobile Account onboarding (`>= 44pt` touch targets, `safe_area` / `keyboard_inset`
/// clearance), Settings -> Accounts layout without overflow, and Offline/Sync status indicators.
pub fn verify_mobile_accounts_and_sync_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store =
        Store::open(&tmp.db).map_err(|e| format!("open mobile account smoke store: {e}"))?;

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile account smoke NormieApp")
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    for key in [
        "onboarding-add-gmail",
        "onboarding-add-icloud",
        "onboarding-add-imap",
        "settings-open-btn",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for {key}"))?;
        if rect[3] < 44.0 || rect[2] < 44.0 {
            return Err(format!(
                "mobile touch target {key} smaller than 44pt: {rect:?}"
            ));
        }
    }

    // Open Gmail onboarding with simulated keyboard inset and verify >= 44pt touch targets.
    rt.try_click("onboarding-add-gmail")
        .map_err(|e| format!("click onboarding-add-gmail: {e}"))?;
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    for key in [
        "add-account-mode-gmail",
        "add-account-mode-icloud",
        "add-account-mode-imap",
        "add-account-email",
        "add-account-cancel",
        "add-account-submit",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for Gmail modal {key}"))?;
        if rect[3] < 44.0 {
            return Err(format!(
                "Gmail modal control {key} height {} < 44pt",
                rect[3]
            ));
        }
        if rect[1] < safe_area[0] || rect[1] + rect[3] > 852.0 - 310.0 {
            return Err(format!(
                "Gmail modal control {key} rect {rect:?} obscured by safe area / keyboard inset"
            ));
        }
    }
    rt.try_click("add-account-cancel")
        .map_err(|e| format!("close Gmail Add Account modal: {e}"))?;
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // Open iCloud onboarding and verify keyboard inset clearance.
    rt.try_click("onboarding-add-icloud")
        .map_err(|e| format!("click onboarding-add-icloud: {e}"))?;
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    for key in [
        "add-account-mode-icloud",
        "add-account-mode-imap",
        "add-account-email",
        "add-account-password",
        "add-account-cancel",
        "add-account-submit",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for {key}"))?;
        if rect[3] < 44.0 {
            return Err(format!("modal control {key} height {} < 44pt", rect[3]));
        }
        if rect[1] < safe_area[0] || rect[1] + rect[3] > 852.0 - 310.0 {
            return Err(format!(
                "modal control {key} rect {rect:?} obscured by safe area / keyboard inset"
            ));
        }
    }

    // Switch to generic IMAP mode with keyboard open and check submit remains above keyboard.
    rt.try_click("add-account-mode-imap")
        .map_err(|e| format!("switch to IMAP mode: {e}"))?;
    let (submit_rect, _) = rt
        .presented("add-account-submit")
        .ok_or_else(|| "missing add-account-submit in IMAP mode".to_string())?;
    if submit_rect[1] + submit_rect[3] > 852.0 - 310.0 {
        return Err(format!(
            "IMAP submit rect {submit_rect:?} obscured by 310pt keyboard inset"
        ));
    }
    rt.try_click("add-account-cancel")
        .map_err(|e| format!("close Add Account modal: {e}"))?;
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    // Open Settings -> Accounts and verify >= 44pt targets and zero overflow warnings.
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open Settings on mobile: {e}"))?;
    rt.try_click("settings-tab-accounts")
        .map_err(|e| format!("open Accounts tab on mobile: {e}"))?;
    for key in [
        "settings-close-btn",
        "settings-tab-accounts",
        "settings-add-gmail",
        "settings-add-icloud",
        "settings-add-imap",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for {key}"))?;
        if rect[3] < 44.0 {
            return Err(format!("settings control {key} height {} < 44pt", rect[3]));
        }
    }
    let settings_warnings: Vec<_> = rt.overflow_warnings();
    if !settings_warnings.is_empty() {
        return Err(format!(
            "unexpected overflow warnings in mobile Settings -> Accounts: {settings_warnings:?}"
        ));
    }
    rt.try_click("settings-close-btn")
        .map_err(|e| format!("close Settings on mobile: {e}"))?;

    // Verify Offline and Synced indicators.
    rt.state.set_network_offline(true);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Offline")
    {
        return Err("mobile sync-badge did not report Sync status: Offline".to_string());
    }
    rt.state.set_network_offline(false);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt
        .accessibility_json()
        .to_string()
        .contains("Sync status: Synced")
    {
        return Err("mobile sync-badge did not recover to Sync status: Synced".to_string());
    }

    // Verify revoked Gmail Account surfaces a >= 44pt one-tap re-auth banner at 393x852.
    let gmail_id = "gmail:mobile@gmail.com".to_string();
    rt.state.accounts.push(Account {
        id: gmail_id.clone(),
        kind: AccountKind::Gmail,
        email: "mobile@gmail.com".to_string(),
        status: AccountStatus::Connected,
        identities: Vec::new(),
    });
    rt.state.set_sync_status(
        &gmail_id,
        AccountSyncStatus::Error(
            "Sign-in required: Token has been expired or revoked.".to_string(),
        ),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let retry_key = format!("retry-sign-in-{gmail_id}");
    let (retry_rect, _) = rt
        .presented(&retry_key)
        .ok_or_else(|| "missing mobile Gmail needs-sign-in retry button".to_string())?;
    if retry_rect[3] < 44.0 || retry_rect[1] + retry_rect[3] > 852.0 - safe_area[2] {
        return Err(format!(
            "mobile Gmail retry button rect {retry_rect:?} violates >= 44pt or safe area"
        ));
    }
    let banner_warnings = overflow_warnings_excluding_split_measure(&rt);
    if !banner_warnings.is_empty() {
        return Err(format!(
            "unexpected overflow warnings on mobile Gmail re-auth banner: {banner_warnings:?}"
        ));
    }

    Ok(())
}

/// Verifies the mobile HTML Reader at iPhone 393×852 @3x: tap Thread to push Reader,
/// safe areas, `>= 44 pt` targets, remote-image tap-to-load, Theme/ColorMode CSS update,
/// bottom triage bar (`Done`, `Snooze`, `Reply`, `More`), and left-edge swipe back.
pub fn verify_mobile_reader_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open mobile reader smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed mobile reader smoke store: {e}"))?;

    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile reader smoke NormieApp")
                .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let first = rt.state.rows[0].clone();
    let first_row_key = format!("row-{}-{}", first.account_id, first.thread_key);
    rt.try_click(&first_row_key)
        .map_err(|e| format!("tap Thread row {first_row_key}: {e}"))?;
    rt.frame(1.0 / 60.0);

    if rt.state.reader.is_none() || rt.native_views().len() != 1 {
        return Err("tapping Thread row on mobile must push Reader and mount 1 NativeView".into());
    }
    if rt.state.rows[0].unread {
        return Err("tapping unread Thread on mobile must clear row.unread".into());
    }
    if rt
        .state
        .store
        .thread_row(&first.account_id, &first.thread_key)
        .map_err(|e| format!("query mobile opened thread row: {e}"))?
        .is_none_or(|r| r.unread)
    {
        return Err("tapping unread Thread on mobile must mark it read in SQLite".into());
    }

    for key in [
        "reader-back",
        "load-images-btn",
        "always-images-btn",
        "reader-done",
        "reader-snooze",
        "reader-reply",
        "reader-more",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for mobile Reader target {key}"))?;
        if rect[2] < 43.9 || rect[3] < 43.9 {
            return Err(format!(
                "mobile Reader target {key} smaller than 44x44 pt: {}x{}",
                rect[2], rect[3]
            ));
        }
    }

    let (back_rect, _) = rt
        .presented("reader-back")
        .ok_or_else(|| "missing reader-back".to_string())?;
    if back_rect[1] < safe_area[0] {
        return Err(format!(
            "reader-back y={} violates top safe area {}",
            back_rect[1], safe_area[0]
        ));
    }
    let (done_rect, _) = rt
        .presented("reader-done")
        .ok_or_else(|| "missing reader-done".to_string())?;
    if done_rect[1] + done_rect[3] > 852.0 - safe_area[2] {
        return Err(format!(
            "reader-done bottom={} violates bottom safe area {}",
            done_rect[1] + done_rect[3],
            852.0 - safe_area[2]
        ));
    }

    let warnings = rt.overflow_warnings();
    if !warnings.is_empty() {
        return Err(format!(
            "unexpected mobile Reader overflow warnings: {warnings:?}"
        ));
    }

    // Remote image toggle + Theme / Color Mode CSS snapshot update.
    let initial_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing initial mobile Reader HTML snapshot".to_string())?;
    if !initial_html
        .contains(r#"<meta name="viewport" content="width=device-width, initial-scale=1.0">"#)
        || !initial_html.contains(crate::reader::build_csp(false))
    {
        return Err("mobile Reader HTML missing viewport meta or failed default CSP".into());
    }
    rt.try_click("load-images-btn")
        .map_err(|e| format!("tap load-images-btn: {e}"))?;
    rt.frame(1.0 / 60.0);
    let unlocked_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot after load-images-btn".to_string())?;
    if !unlocked_html.contains(crate::reader::build_csp(true)) {
        return Err("load-images-btn did not unlock remote images in Reader HTML CSP".into());
    }

    rt.state
        .choose_theme("dracula", ColorMode::Dark, true, None);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let dracula_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Dracula Reader HTML snapshot".to_string())?;
    if !dracula_html.contains("color-scheme: dark;") || dracula_html == unlocked_html {
        return Err("Theme/ColorMode change did not update mobile Reader HTML CSS".into());
    }

    // More sheet unmounts NativeView cleanly and restores on Cancel.
    rt.try_click("reader-more")
        .map_err(|e| format!("tap reader-more: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.find("reader-more-sheet").is_none() || !rt.native_views().is_empty() {
        return Err("reader-more must open sheet and unmount NativeView".into());
    }
    rt.try_click("reader-more-cancel")
        .map_err(|e| format!("tap reader-more-cancel: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.find("reader-more-sheet").is_some() || rt.native_views().len() != 1 {
        return Err("reader-more-cancel must restore Reader NativeView".into());
    }

    // Bottom triage bar: Done marks active Thread Done.
    rt.try_click("reader-done")
        .map_err(|e| format!("tap reader-done: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.rows.iter().any(|r| r.key == first.key) {
        return Err("reader-done did not mark active Thread Done".into());
    }

    // Left-edge swipe back closes Reader back to Unified Inbox.
    mobile_touch_swipe(&mut rt, 1, (8.0, 320.0), (140.0, 322.0), 0.2);
    if rt.state.reader.is_some() || rt.find("inbox-scroll").is_none() {
        return Err("left-edge swipe back did not close Reader to Unified Inbox".into());
    }

    // Pending-body Thread: opens with "Downloading this message…", reloads live when body
    // arrives via on_threads_changed, and does not serve a stale cached placeholder on reopen.
    let pending_acct = "fake:me@example.com";
    let pending_uid = 9999;
    let pending_tid = "smoke-pending-body";
    rt.state
        .store
        .apply_changes(
            pending_acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: None,
                reset: false,
                headers: vec![RemoteHeader {
                    uid: pending_uid,
                    remote_id: "gm-9999".to_string(),
                    thread_id: Some(pending_tid.to_string()),
                    message_id: Some("<smoke-pending-9999@normie.test>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Smoke Pending Body".to_string(),
                    from: Some(Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: 1_700_000_010_000,
                    flags: vec![],
                    labels: vec!["\\Inbox".to_string()],
                    is_list: Some(false),
                }],
                flag_changes: vec![],
                vanished: vec![],
            },
            1_700_000_010_000,
        )
        .map_err(|e| format!("apply header-only thread in mobile reader smoke: {e}"))?;
    rt.state
        .refresh_inbox()
        .map_err(|e| format!("refresh inbox for pending-body smoke: {e}"))?;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let _ = rt.scroll_to_top();
    rt.frame(1.0 / 60.0);

    let pending_row_key = format!("row-{pending_acct}-{pending_tid}");
    rt.try_click(&pending_row_key)
        .map_err(|e| format!("open pending-body thread in mobile Reader: {e}"))?;
    rt.frame(1.0 / 60.0);
    let placeholder_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing placeholder Reader HTML snapshot".to_string())?;
    if !placeholder_html.contains("Downloading this message…") {
        return Err("expected 'Downloading this message…' before body download".into());
    }

    let put_res = rt
        .state
        .store
        .put_bodies(
            pending_acct,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: pending_uid,
                raw: b"From: Ada <ada@example.com>\r\nSubject: Smoke Pending Body\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Mobile Smoke Body Loaded</p>\r\n".to_vec(),
                text: "Mobile Smoke Body Loaded".to_string(),
            }],
        )
        .map_err(|e| format!("put pending body in mobile smoke: {e}"))?;
    rt.state.on_threads_changed(&put_res.thread_keys);
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let live_loaded_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing reloaded Reader HTML snapshot".to_string())?;
    if live_loaded_html.contains("Downloading this message…")
        || !live_loaded_html.contains("Mobile Smoke Body Loaded")
    {
        return Err(
            "mobile Reader stayed stuck on 'Downloading this message…' after body arrival".into(),
        );
    }

    rt.try_click("reader-back")
        .map_err(|e| format!("close reloaded mobile Reader: {e}"))?;
    rt.frame(1.0 / 60.0);
    let _ = rt.scroll_to_top();
    rt.frame(1.0 / 60.0);
    rt.try_click(&pending_row_key)
        .map_err(|e| format!("reopen mobile Reader after body arrival: {e}"))?;
    rt.frame(1.0 / 60.0);
    let reopened_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing reopened Reader HTML snapshot".to_string())?;
    if reopened_html.contains("Downloading this message…")
        || !reopened_html.contains("Mobile Smoke Body Loaded")
    {
        return Err("reopened mobile Reader served stale 'Downloading this message…' cache".into());
    }

    Ok(())
}

/// Verifies mobile Composer, floating bottom-right Compose button, keyboard inset layout,
/// draft persistence on rest/suspension, compose -> send -> Undo Send (`Outbox` + bg task),
/// and Reply `Identity` defaulting at iPhone 393×852 @3x.
pub fn verify_mobile_composer_and_undo_send_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store =
        Store::open(&tmp.db).map_err(|e| format!("open mobile composer smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed mobile composer smoke store: {e}"))?;

    let acct_id = "fake:me@example.com";
    store
        .set_identities(
            acct_id,
            &[
                "me@example.com".to_string(),
                "alias@example.com".to_string(),
            ],
        )
        .map_err(|e| format!("set identities: {e}"))?;
    store
        .set_mailboxes(
            acct_id,
            &[Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .map_err(|e| format!("set mailboxes: {e}"))?;
    let reply_raw = concat!(
        "From: Grace <grace@example.com>\r\n",
        "To: Alias <alias@example.com>\r\n",
        "Subject: Mobile Alias Thread\r\n",
        "Message-ID: <mobile-smoke-1@example.com>\r\n",
        "Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Reply to alias please.\r\n"
    );
    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "1".to_string(),
            uid_next: 901,
            highest_modseq: Some("100".to_string()),
        }),
        reset: false,
        headers: vec![RemoteHeader {
            uid: 900,
            remote_id: "900".to_string(),
            thread_id: Some("th-mobile-smoke-reply".to_string()),
            message_id: Some("<mobile-smoke-1@example.com>".to_string()),
            in_reply_to: None,
            references: None,
            from: Some(Address {
                name: Some("Grace".to_string()),
                address: "grace@example.com".to_string(),
            }),
            to: vec![Address {
                name: Some("Alias".to_string()),
                address: "alias@example.com".to_string(),
            }],
            subject: "Mobile Alias Thread".to_string(),
            date: 1_700_000_090_000,
            flags: vec![],
            labels: vec!["\\Inbox".to_string()],
            is_list: Some(false),
        }],
        flag_changes: vec![],
        vanished: vec![],
    };
    store
        .apply_changes(acct_id, "INBOX", &batch, 1_700_000_090_000)
        .map_err(|e| format!("apply reply thread changes: {e}"))?;
    store
        .put_bodies(
            acct_id,
            "INBOX",
            &[BodyInput {
                uid: 900,
                raw: reply_raw.as_bytes().to_vec(),
                text: "Reply to alias please.".to_string(),
            }],
        )
        .map_err(|e| format!("put reply thread body: {e}"))?;

    let store_check = store.clone();
    let bg_events = Arc::new(Mutex::new(Vec::<bool>::new()));
    let bg_events_cb = Arc::clone(&bg_events);

    let mut rt = App::new(app_spec(placeholder_init))
        .on_rest(crate::app::on_rest)
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile composer smoke NormieApp")
                .with_accounts(vec![Account {
                    id: acct_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: vec![
                        Identity {
                            account_id: acct_id.to_string(),
                            name: Some("Primary".to_string()),
                            address: "me@example.com".to_string(),
                        },
                        Identity {
                            account_id: acct_id.to_string(),
                            name: Some("Alias".to_string()),
                            address: "alias@example.com".to_string(),
                        },
                    ],
                }])
                .with_draft_save_ms(800)
                .with_outbox_bg_task_handler(Arc::new(move |active| {
                    bg_events_cb.lock().unwrap().push(active);
                }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Floating bottom-right Compose button clears bottom safe area and >= 44pt target.
    let (fab_rect, _) = rt
        .presented("tool-compose-btn")
        .ok_or_else(|| "missing floating tool-compose-btn".to_string())?;
    if fab_rect[2] < 44.0
        || fab_rect[3] < 44.0
        || fab_rect[0] < 300.0
        || fab_rect[1] < 700.0
        || fab_rect[1] + fab_rect[3] > 852.0 - safe_area[2]
    {
        return Err(format!("mobile Compose FAB geometry invalid: {fab_rect:?}"));
    }

    rt.try_click("tool-compose-btn")
        .map_err(|e| format!("tap mobile Compose FAB: {e}"))?;
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    let kb_top = 852.0 - 310.0;
    let (modal_rect, _) = rt
        .presented("composer-modal")
        .ok_or_else(|| "missing mobile composer-modal".to_string())?;
    if modal_rect[0] > 0.5
        || modal_rect[2] < 392.0
        || modal_rect[1] > safe_area[0] + 0.5
        || modal_rect[1] + modal_rect[3] < kb_top - 1.0
    {
        return Err(format!(
            "mobile composer-modal did not fill full viewport (safe_top={}, kb_top={kb_top}): {modal_rect:?}",
            safe_area[0]
        ));
    }
    let (footer_rect, _) = rt
        .presented("composer-footer")
        .ok_or_else(|| "missing mobile composer-footer".to_string())?;
    if footer_rect[1] + footer_rect[3] < kb_top - 1.0
        || footer_rect[1] + footer_rect[3] > kb_top + 0.5
    {
        return Err(format!(
            "mobile composer-footer not docked above kb_top={kb_top}: {footer_rect:?}"
        ));
    }
    for key in [
        "composer-close-btn",
        "composer-send-btn",
        "composer-from-btn",
        "composer-copies-btn",
        "composer-attach-btn",
        "composer-attach-photo-btn",
        "composer-remind-btn",
        "composer-send-later-btn",
        "composer-discard-btn",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing mobile composer control {key}"))?;
        if rect[3] < 44.0 || rect[1] < safe_area[0] || rect[1] + rect[3] > kb_top {
            return Err(format!(
                "mobile composer control {key} rect {rect:?} invalid for safe_top={} kb_top={kb_top}",
                safe_area[0]
            ));
        }
    }
    if rt.find("composer-snippets-btn").is_some() {
        return Err("mobile composer must not render desktop Snippets button".to_string());
    }
    let (body_rect, _) = rt
        .presented("composer-body")
        .ok_or_else(|| "missing composer-body".to_string())?;
    if body_rect[3] < 80.0 || body_rect[1] < safe_area[0] || body_rect[1] + body_rect[3] > kb_top {
        return Err(format!(
            "composer-body rect {body_rect:?} unusable above keyboard_top={kb_top}"
        ));
    }
    let composer_warnings = rt.overflow_warnings();
    if !composer_warnings.is_empty() {
        return Err(format!(
            "unexpected overflow warnings in mobile composer: {composer_warnings:?}"
        ));
    }

    // 2. Type recipient, subject, Markdown body; verify background/rest flushes dirty draft.
    rt.try_click("composer-to")
        .map_err(|e| format!("focus mobile composer-to: {e}"))?;
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject")
        .map_err(|e| format!("focus mobile composer-subject: {e}"))?;
    for ch in "Mobile Smoke".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body")
        .map_err(|e| format!("focus mobile composer-body: {e}"))?;
    for ch in "Hello **iPhone**".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    let _ = rt.update_if(crate::app::on_rest);
    let drafts = store_check
        .list_drafts()
        .map_err(|e| format!("list drafts after rest flush: {e}"))?;
    if drafts.len() != 1 || drafts[0].subject != "Mobile Smoke" {
        return Err(format!("expected flushed draft in SQLite, got {drafts:?}"));
    }

    // 3. Send -> Outbox 5s window + bg task active -> Undo Send restores Composer & ends bg task.
    rt.try_click("composer-send-btn")
        .map_err(|e| format!("tap composer-send-btn: {e}"))?;
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    if rt.state.composer.is_some()
        || rt.find("outbox-toast").is_none()
        || bg_events.lock().unwrap().last().copied() != Some(true)
    {
        return Err("Send on mobile must queue Outbox, show toast, and start bg task".to_string());
    }
    let outbox = store_check
        .list_outbox()
        .map_err(|e| format!("list outbox after send: {e}"))?;
    if outbox.len() != 1 || outbox[0].message.body != "Hello **iPhone**" {
        return Err(format!("unexpected mobile outbox item: {outbox:?}"));
    }
    let html = normie_sync::smtp::markdown_to_html(&outbox[0].message.body);
    if !html.contains("<strong>iPhone</strong>") {
        return Err(format!("Markdown->HTML did not render strong tag: {html}"));
    }

    let (undo_rect, _) = rt
        .presented("outbox-undo-btn")
        .ok_or_else(|| "missing outbox-undo-btn".to_string())?;
    let (toast_rect, _) = rt
        .presented("outbox-toast")
        .ok_or_else(|| "missing outbox-toast".to_string())?;
    if undo_rect[3] < 44.0
        || toast_rect[1] + toast_rect[3] > 852.0 - safe_area[2]
        || toast_rect[0] + toast_rect[2] > fab_rect[0] - 2.0
    {
        return Err(format!(
            "mobile outbox-toast geometry invalid: toast={toast_rect:?} undo={undo_rect:?} fab={fab_rect:?}"
        ));
    }

    rt.try_click("outbox-undo-btn")
        .map_err(|e| format!("tap mobile outbox-undo-btn: {e}"))?;
    if bg_events.lock().unwrap().last().copied() != Some(false)
        || !store_check
            .list_outbox()
            .map_err(|e| format!("list outbox after undo: {e}"))?
            .is_empty()
    {
        return Err("Undo Send did not cancel Outbox item and end bg task".to_string());
    }
    let restored = rt
        .state
        .composer
        .as_ref()
        .ok_or_else(|| "Undo Send did not reopen Composer".to_string())?;
    if restored.to.formatted() != "alice@example.com"
        || restored.subject.text != "Mobile Smoke"
        || restored.body.text != "Hello **iPhone**"
    {
        return Err("Undo Send did not restore Composer fields".to_string());
    }
    rt.try_click("composer-discard-btn")
        .map_err(|e| format!("discard restored composer: {e}"))?;

    // 4. Open Thread addressed to `alias@example.com`, tap Reply, verify Identity default & switch.
    let reply_row_key = format!("row-{acct_id}-th-mobile-smoke-reply");
    rt.try_click(&reply_row_key)
        .map_err(|e| format!("open mobile reply thread: {e}"))?;
    rt.try_click("reader-reply")
        .map_err(|e| format!("tap reader-reply: {e}"))?;
    let reply_c = rt
        .state
        .composer
        .as_ref()
        .ok_or_else(|| "reader-reply did not open Composer".to_string())?;
    if reply_c.from.address != "alias@example.com" {
        return Err(format!(
            "expected Reply Identity default alias@example.com, got {}",
            reply_c.from.address
        ));
    }
    rt.try_click("composer-from-btn")
        .map_err(|e| format!("open Identity picker on mobile Reply: {e}"))?;
    rt.try_click("composer-identity-option-0")
        .map_err(|e| format!("select primary Identity on mobile Reply: {e}"))?;
    if rt
        .state
        .composer
        .as_ref()
        .is_none_or(|c| c.from.address != "me@example.com")
    {
        return Err("mobile Identity picker did not switch From address".to_string());
    }

    Ok(())
}

/// Verifies mobile Composer file and photo attachment flows (`Tx::pick_files` and
/// `Tx::pick_photos`), durable staging, `>= 44 pt` removable chips, removal before send,
/// and multipart MIME construction at iPhone `393×852 @3x`.
pub fn verify_mobile_composer_attachments_smoke() -> Result<(), String> {
    use normie_core::mime::{extract_attachment_content, extract_attachments};
    use normie_sync::smtp::build_mime;

    let tmp = TempSmokeDir::new()?;
    let staging_dir = tmp.dir.join("composer-attachments");
    let staging_dir_init = staging_dir.clone();
    let store =
        Store::open(&tmp.db).map_err(|e| format!("open mobile attachments smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed mobile attachments smoke store: {e}"))?;

    let acct_id = "fake:me@example.com";
    let store_check = store.clone();
    let mut rt = App::new(app_spec(placeholder_init))
        .on_rest(crate::app::on_rest)
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile attachments smoke NormieApp")
                .with_accounts(vec![Account {
                    id: acct_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
                .with_attachment_service(
                    AttachmentService::default()
                        .with_staging_dir(staging_dir_init.clone())
                        .with_rune_file_picker(true),
                )
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.try_click("tool-compose-btn")
        .map_err(|e| format!("open mobile composer for attachments smoke: {e}"))?;
    rt.try_click("composer-to")
        .map_err(|e| format!("focus composer-to: {e}"))?;
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject")
        .map_err(|e| format!("focus composer-subject: {e}"))?;
    for ch in "Mobile Attachments".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    // 1. Attach file via Tx::pick_files (pathless FileHandle materialized to staging_dir).
    let file_bytes = b"smoke mobile file attachment".to_vec();
    rt.try_click("composer-attach-btn")
        .map_err(|e| format!("tap mobile composer-attach-btn: {e}"))?;
    if rt.file_dialog().is_none() || !rt.file_dialog_handles() {
        return Err("composer-attach-btn did not open Rune handle file picker".to_string());
    }
    rt.resolve_file_dialog_handles(Some(vec![rune::FileHandle::from_bytes(
        "brief.txt",
        file_bytes.clone(),
    )]))
    .map_err(|e| format!("resolve mobile file picker: {e}"))?;
    rt.frame(1.0 / 60.0);

    // 2. Attach photo via Tx::pick_photos.
    let photo_bytes = b"\x89PNG\r\n\x1a\nsmoke-mobile-photo".to_vec();
    rt.try_click("composer-attach-photo-btn")
        .map_err(|e| format!("tap mobile composer-attach-photo-btn: {e}"))?;
    if rt.file_dialog().is_none() || !rt.file_dialog_handles() {
        return Err("composer-attach-photo-btn did not open Rune photo picker".to_string());
    }
    rt.resolve_file_dialog_handles(Some(vec![
        rune::FileHandle::from_bytes("IMG_0099.png", photo_bytes.clone()).with_mime("image/png"),
    ]))
    .map_err(|e| format!("resolve mobile photo picker: {e}"))?;
    rt.frame(1.0 / 60.0);

    let attachments = &rt
        .state
        .composer
        .as_ref()
        .ok_or_else(|| "composer closed unexpectedly".to_string())?
        .attachments;
    if attachments.len() != 2 {
        return Err(format!("expected 2 attachments, got {}", attachments.len()));
    }
    let staged_file = PathBuf::from(
        attachments[0]
            .path
            .as_deref()
            .ok_or_else(|| "missing staged path for file".to_string())?,
    );
    let staged_photo = PathBuf::from(
        attachments[1]
            .path
            .as_deref()
            .ok_or_else(|| "missing staged path for photo".to_string())?,
    );
    if !staged_file.starts_with(&staging_dir) || !staged_photo.starts_with(&staging_dir) {
        return Err("mobile attachments were not materialized into staging_dir".to_string());
    }

    // 3. Verify >= 44 pt chip and remove button geometry, then remove the file attachment.
    for idx in 0..2 {
        let (chip_rect, _) = rt
            .presented(&format!("composer-attachment-{idx}"))
            .ok_or_else(|| format!("missing composer-attachment-{idx}"))?;
        let (rem_rect, _) = rt
            .presented(&format!("composer-attachment-remove-{idx}"))
            .ok_or_else(|| format!("missing composer-attachment-remove-{idx}"))?;
        if chip_rect[3] < 44.0 || rem_rect[2] < 44.0 || rem_rect[3] < 44.0 {
            return Err(format!(
                "mobile attachment {idx} touch target < 44pt: chip={chip_rect:?} remove={rem_rect:?}"
            ));
        }
    }
    let warnings = rt.overflow_warnings();
    if !warnings.is_empty() {
        return Err(format!(
            "unexpected overflow warnings in mobile attachment smoke: {warnings:?}"
        ));
    }

    rt.try_click("composer-attachment-remove-0")
        .map_err(|e| format!("remove mobile attachment 0: {e}"))?;
    if staged_file.exists() {
        return Err("removing attachment did not clean up staged file".to_string());
    }

    // 4. Send and verify MIME payload excludes removed file and includes photo.
    rt.try_click("composer-send-btn")
        .map_err(|e| format!("send mobile attachment message: {e}"))?;
    let outbox = store_check
        .list_outbox()
        .map_err(|e| format!("list outbox: {e}"))?;
    if outbox.len() != 1 {
        return Err(format!("expected 1 outbox item, got {}", outbox.len()));
    }
    let built = build_mime(
        &outbox[0].message,
        &outbox[0].message_id,
        Some(1_700_000_000),
    )
    .map_err(|e| format!("build_mime failed: {e}"))?;
    let parsed = extract_attachments(&built.raw);
    if parsed.len() != 1 || parsed[0].filename != "IMG_0099.png" {
        return Err(format!(
            "unexpected MIME attachments after removal: {parsed:?}"
        ));
    }
    let content = extract_attachment_content(&built.raw, 0)
        .ok_or_else(|| "missing extracted MIME attachment content".to_string())?;
    if content.content != photo_bytes {
        return Err("MIME attachment bytes did not match picked photo".to_string());
    }

    Ok(())
}

/// Verifies mobile Search (safe areas, >= 44 pt targets, offline local FTS5, and explicit
/// `"Search server"`) plus searchable `Labels` bottom sheet (Gmail multi-select via Reader
/// `More` -> `Label` and folder-only IMAP single-move) at iPhone `393×852 @3x`.
pub fn verify_mobile_search_and_labels_smoke() -> Result<(), String> {
    use crate::ui::search::ServerSearchState;
    use normie_sync::provider::{FakeMailProvider, MailProvider};

    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open mobile search smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed mobile search smoke store: {e}"))?;

    let older_raw = b"From: Katherine Johnson <katherine@example.com>\r\n\
Subject: Archived Smoke Telemetry\r\n\
Date: Sun, 01 Jan 2023 10:00:00 +0000\r\n\
Message-ID: <smoke-orbit@normie.test>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
Older orbital smoke-telemetry-needle record.\r\n"
        .to_vec();
    let fake_provider = FakeMailProvider::gmail("me@example.com")
        .with_account_id("fake:me@example.com")
        .with_raw_message("[Gmail]/All Mail", 997, older_raw);

    let icloud = "imap:bob@icloud.com";
    store
        .upsert_account(icloud, AccountKind::Imap, "bob@icloud.com")
        .map_err(|e| format!("upsert smoke icloud account: {e}"))?;
    store
        .set_mailboxes(
            icloud,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Projects".to_string(),
                    role: None,
                },
            ],
        )
        .map_err(|e| format!("set smoke icloud mailboxes: {e}"))?;
    store
        .apply_changes(
            icloud,
            "INBOX",
            &ApplyChangesBatch {
                headers: vec![RemoteHeader {
                    uid: 1,
                    remote_id: "INBOX:1".to_string(),
                    thread_id: None,
                    message_id: Some("<ic-smoke-1@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "iCloud Smoke Folder Item".to_string(),
                    from: Some(Address {
                        name: Some("Bob".to_string()),
                        address: "bob@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "bob@icloud.com".to_string(),
                    }],
                    date: 1_800_000_000_000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            1_800_000_000_000,
        )
        .map_err(|e| format!("seed smoke icloud row: {e}"))?;

    let store_check = store.clone();
    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            let providers: Vec<Box<dyn MailProvider>> = vec![Box::new(fake_provider)];
            NormieApp::from_store_with_providers(
                store,
                providers,
                Appearance::default(),
                ColorMode::System,
            )
            .expect("init mobile search smoke NormieApp")
            .with_accounts(vec![
                Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
                Account {
                    id: icloud.to_string(),
                    kind: AccountKind::Imap,
                    email: "bob@icloud.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
            ])
            .with_app_handle(handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Offline local FTS5 search.
    rt.state.set_network_offline(true);
    rt.try_click("tool-search-btn")
        .map_err(|e| format!("tap tool-search-btn: {e}"))?;
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    for key in ["search-input", "search-close-btn"] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing presented rect for {key}"))?;
        if rect[2] < 43.9 || rect[3] < 43.9 || rect[1] < safe_area[0] || rect[1] + rect[3] > 542.5 {
            return Err(format!("mobile search control {key} invalid rect {rect:?}"));
        }
    }
    for ch in "budget".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    if rt.state.search.results.is_empty() {
        return Err("mobile local FTS5 search returned no results offline".to_string());
    }
    let search_warnings = overflow_warnings_excluding_split_measure(&rt);
    if !search_warnings.is_empty() {
        return Err(format!(
            "unexpected overflow warnings in mobile search: {search_warnings:?}"
        ));
    }

    // 2. Online explicit "Search server" fetches older archived message and opens it in Reader.
    rt.try_click("search-close-btn")
        .map_err(|e| format!("close mobile search: {e}"))?;
    rt.state.set_network_offline(false);
    rt.try_click("tool-search-btn")
        .map_err(|e| format!("reopen mobile search: {e}"))?;
    rt.frame(1.0 / 60.0);
    for ch in "smoke-telemetry-needle".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    if !rt.state.search.results.is_empty() {
        return Err(
            "older server message should not be in SQLite before Search server".to_string(),
        );
    }
    let (srv_rect, _) = rt
        .presented("search-server-btn")
        .ok_or_else(|| "missing presented search-server-btn".to_string())?;
    if srv_rect[3] < 43.9 {
        return Err(format!("search-server-btn height {} < 44pt", srv_rect[3]));
    }
    rt.try_click("search-server-btn")
        .map_err(|e| format!("tap search-server-btn: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !matches!(
        rt.state.search.server,
        ServerSearchState::Done { fetched: 1 }
    ) || rt.state.search.results.len() != 1
    {
        return Err("mobile Search server did not fetch archived result".to_string());
    }
    let srv_res = rt.state.search.results[0].clone();
    let srv_res_key = format!(
        "search-result-{}-{}",
        srv_res.account_id, srv_res.thread_key
    );
    rt.try_click(&srv_res_key)
        .map_err(|e| format!("open server result in Reader: {e}"))?;
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    if rt.state.reader.as_ref().map(|r| r.key.as_str()) != Some(srv_res.key.as_str()) {
        return Err("tapping mobile server search result did not open Reader".to_string());
    }

    // 3. Labels bottom sheet from Reader More -> Label (multi-select on Gmail) + folder-only single-move.
    rt.try_click("reader-more")
        .map_err(|e| format!("tap reader-more: {e}"))?;
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more-label")
        .map_err(|e| format!("tap reader-more-label: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !rt.state.label_picker.open || rt.state.label_picker.thread_key != srv_res.key {
        return Err(
            "Reader More -> Label did not open LabelPicker for active Reader Thread".to_string(),
        );
    }
    rt.try_click("label-picker-item-Travel")
        .map_err(|e| format!("apply Travel from Reader: {e}"))?;
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more")
        .map_err(|e| format!("reopen reader-more: {e}"))?;
    rt.frame(1.0 / 60.0);
    rt.try_click("reader-more-label")
        .map_err(|e| format!("reopen reader-more-label: {e}"))?;
    rt.frame(1.0 / 60.0);
    rt.try_click("label-picker-item-Receipts")
        .map_err(|e| format!("multi-select Receipts from Reader: {e}"))?;
    rt.frame(1.0 / 60.0);
    let labeled = store_check
        .thread_row(&srv_res.account_id, &srv_res.thread_key)
        .map_err(|e| format!("query labeled thread: {e}"))?
        .ok_or_else(|| "missing labeled thread row".to_string())?;
    if labeled.tags.labels != vec!["Travel".to_string(), "Receipts".to_string()] {
        return Err(format!(
            "expected Gmail multi-select labels [Travel, Receipts], got {:?}",
            labeled.tags.labels
        ));
    }

    rt.try_click("reader-back")
        .map_err(|e| format!("close Reader via reader-back: {e}"))?;
    rt.frame(1.0 / 60.0);
    let ic_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.account_id == icloud)
        .ok_or_else(|| "missing folder-only iCloud row in Inbox".to_string())?
        .clone();
    if !rt.state.open_label_picker_for_key(&ic_row.key, None) {
        return Err("open_label_picker_for_key failed for iCloud row".to_string());
    }
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !rt.state.label_picker.moves {
        return Err("expected moves=true for folder-only iCloud row".to_string());
    }
    rt.try_click("label-picker-item-Projects")
        .map_err(|e| format!("single-move iCloud row to Projects: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.state.rows.iter().any(|r| r.key == ic_row.key) {
        return Err("single-move to Projects did not remove iCloud row from Inbox".to_string());
    }

    Ok(())
}

/// Verifies mobile `Send Later` best-effort copy (`"Sends on next refresh or when Normie opens"`),
/// safe-area/keyboard geometry, non-`beginBackgroundTask` queueing, and setting a `Reminder` on a
/// sent `Thread` from Reader `More` returning it to `Unified Inbox` at `393×852 @3x`.
pub fn verify_mobile_send_later_and_reminder_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open send-later smoke store: {e}"))?;
    let base_ms = 1_700_000_000_000i64;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(base_ms),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed send-later smoke store: {e}"))?;

    let acct_id = "fake:me@example.com";
    store
        .apply_changes(
            acct_id,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 951,
                    highest_modseq: Some("950".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 950,
                    remote_id: "950".to_string(),
                    thread_id: Some("th-smoke-sent-rem".to_string()),
                    message_id: Some("<smoke-sent-rem@normie.test>".to_string()),
                    in_reply_to: None,
                    references: None,
                    from: Some(Address {
                        name: Some("Me".to_string()),
                        address: "me@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }],
                    subject: "Smoke Sent Followup".to_string(),
                    date: base_ms - 60_000,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["\\Sent".to_string()],
                    is_list: Some(false),
                }],
                flag_changes: vec![],
                vanished: vec![],
            },
            base_ms,
        )
        .map_err(|e| format!("apply sent thread smoke: {e}"))?;
    store
        .put_bodies(
            acct_id,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 950,
                raw: b"From: Me <me@example.com>\r\nTo: Ada <ada@example.com>\r\nSubject: Smoke Sent Followup\r\nMessage-ID: <smoke-sent-rem@normie.test>\r\n\r\nChecking in.\r\n".to_vec(),
                text: "Checking in.".to_string(),
            }],
        )
        .map_err(|e| format!("put sent thread smoke body: {e}"))?;

    let store_check = store.clone();
    let bg_events = Arc::new(Mutex::new(Vec::<bool>::new()));
    let bg_events_cb = Arc::clone(&bg_events);

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init mobile send-later smoke NormieApp")
                .with_accounts(vec![Account {
                    id: acct_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
                .with_outbox_bg_task_handler(Arc::new(move |active| {
                    bg_events_cb.lock().unwrap().push(active);
                }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Send Later picker shows honest ADR-0002 copy, fits above keyboard, and skips bg task.
    rt.try_click("tool-compose-btn")
        .map_err(|e| format!("open composer for Send Later smoke: {e}"))?;
    rt.try_click("composer-to")
        .map_err(|e| format!("focus composer-to: {e}"))?;
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject")
        .map_err(|e| format!("focus composer-subject: {e}"))?;
    for ch in "Smoke Send Later".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body")
        .map_err(|e| format!("focus composer-body: {e}"))?;
    for ch in "Schedule me".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    rt.try_click("composer-send-later-btn")
        .map_err(|e| format!("open Send Later picker: {e}"))?;
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);
    if rt.find("when-picker-send-later-note").is_none()
        || !rt
            .accessibility_json()
            .to_string()
            .contains("Sends on next refresh or when Normie opens")
    {
        return Err("Send Later picker missing honest best-effort copy on mobile".to_string());
    }
    let kb_top = 852.0 - 310.0;
    let (modal_rect, _) = rt
        .presented("composer-modal")
        .ok_or_else(|| "missing mobile composer-modal".to_string())?;
    if modal_rect[0] > 0.5
        || modal_rect[2] < 392.0
        || modal_rect[1] > safe_area[0] + 0.5
        || modal_rect[1] + modal_rect[3] < kb_top - 1.0
    {
        return Err(format!(
            "mobile composer-modal did not fill full viewport (safe_top={}, kb_top={kb_top}): {modal_rect:?}",
            safe_area[0]
        ));
    }
    let (footer_rect, _) = rt
        .presented("composer-footer")
        .ok_or_else(|| "missing mobile composer-footer".to_string())?;
    if footer_rect[1] + footer_rect[3] < kb_top - 1.0
        || footer_rect[1] + footer_rect[3] > kb_top + 0.5
    {
        return Err(format!(
            "mobile composer-footer not docked above kb_top={kb_top}: {footer_rect:?}"
        ));
    }
    for key in [
        "when-picker-close-btn",
        "when-picker-input",
        "when-picker-choice-0",
    ] {
        let (rect, _) = rt
            .presented(key)
            .ok_or_else(|| format!("missing WhenPicker target {key}"))?;
        if rect[3] < 44.0 || rect[1] < safe_area[0] || rect[1] + rect[3] > kb_top {
            return Err(format!(
                "WhenPicker target {key} invalid geometry {rect:?} for safe_top={} kb_top={kb_top}",
                safe_area[0]
            ));
        }
    }
    let warnings = rt.overflow_warnings();
    if !warnings.is_empty() {
        return Err(format!(
            "overflow warnings in Send Later picker: {warnings:?}"
        ));
    }

    rt.try_click("when-picker-input")
        .map_err(|e| format!("focus when-picker-input: {e}"))?;
    for ch in "in 2 hours".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);
    if rt.state.when_picker.open || rt.state.composer.is_some() {
        return Err("confirming Send Later must close WhenPicker and Composer".to_string());
    }
    let outbox = store_check
        .list_outbox()
        .map_err(|e| format!("list outbox after Send Later: {e}"))?;
    if outbox.len() != 1 || outbox[0].send_at - outbox[0].created_at <= 60_000 {
        return Err(format!("unexpected Send Later outbox item: {outbox:?}"));
    }
    if bg_events.lock().unwrap().contains(&true) {
        return Err("Send Later must not activate beginBackgroundTask".to_string());
    }

    // 2. Sent Thread Reminder from Reader More -> returns to Unified Inbox when due.
    rt.try_click("tool-search-btn")
        .map_err(|e| format!("open search for sent thread: {e}"))?;
    for ch in "Smoke Sent Followup".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click(&format!("search-result-{acct_id}-th-smoke-sent-rem"))
        .map_err(|e| format!("open sent thread search result: {e}"))?;
    if let (Some((toast_rect, _)), Some((bar_rect, _))) = (
        rt.presented("outbox-toast"),
        rt.presented("reader-bottom-bar"),
    ) && toast_rect[1] + toast_rect[3] > bar_rect[1]
    {
        return Err(format!(
            "outbox-toast {toast_rect:?} overlaps reader-bottom-bar {bar_rect:?}"
        ));
    }
    rt.try_click("reader-more")
        .map_err(|e| format!("open Reader More on sent thread: {e}"))?;
    let (rem_rect, _) = rt
        .presented("reader-more-remind")
        .ok_or_else(|| "missing reader-more-remind on sent Thread".to_string())?;
    if rem_rect[3] < 44.0 {
        return Err(format!("reader-more-remind height {} < 44pt", rem_rect[3]));
    }
    rt.try_click("reader-more-remind")
        .map_err(|e| format!("tap reader-more-remind: {e}"))?;
    rt.try_click("when-picker-input")
        .map_err(|e| format!("focus when-picker-input for Reminder: {e}"))?;
    for ch in "in 2 hours".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    let reminders = store_check
        .list_reminders()
        .map_err(|e| format!("list reminders: {e}"))?;
    if reminders.len() != 1 {
        return Err(format!("expected 1 Reminder in SQLite, got {reminders:?}"));
    }
    let due_at = reminders[0].due_at;
    rt.try_click("reader-back")
        .map_err(|e| format!("close Reader via reader-back: {e}"))?;
    let fired = store_check
        .fire_reminders(due_at + 1_000)
        .map_err(|e| format!("fire due reminder in smoke: {e}"))?;
    if fired.len() != 1 {
        return Err(format!("expected 1 FiredReminder, got {fired:?}"));
    }
    rt.state
        .refresh_inbox()
        .map_err(|e| format!("refresh inbox after reminder fired: {e}"))?;
    rt.frame(1.0 / 60.0);
    if !rt
        .state
        .rows
        .first()
        .is_some_and(|r| r.thread_key == "th-smoke-sent-rem" && r.tags.reminder)
    {
        return Err("due Reminder did not return sent Thread to top of Inbox".to_string());
    }

    Ok(())
}

/// Verifies mobile Settings at iPhone `393×852 @3x`: Appearance (`Theme` & `Color Mode` updating
/// Reader CSS), `Splits` notification toggles & reordering reflected in the top pill strip, and
/// `Accounts` removal cleaning SQLite, `accounts.json`, `CredentialStore`, and badge count.
pub fn verify_mobile_settings_smoke() -> Result<(), String> {
    use crate::shell::{BadgeSink, NotificationSink, RecordingBadgeSink};
    use normie_core::safe_storage::{AccountRecord, ElectronAccountStatus, write_accounts_file};

    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open mobile settings store: {e}"))?;
    let cred_store: Arc<dyn CredentialStore> = Arc::new(RuneCredentialStore::memory());
    let badge_sink = Arc::new(RecordingBadgeSink::default());
    let notify_sink = Arc::new(RecordingNotificationSink::default());

    let keep_id = "gmail:keep@gmail.com";
    let victim_id = "icloud:bye@icloud.com";
    let accounts_path = accounts_file_path(&tmp.dir);
    write_accounts_file(
        &accounts_path,
        &[
            AccountRecord {
                id: keep_id.to_string(),
                kind: AccountKind::Gmail,
                email: "keep@gmail.com".to_string(),
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            },
            AccountRecord {
                id: victim_id.to_string(),
                kind: AccountKind::Imap,
                email: "bye@icloud.com".to_string(),
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            },
        ],
    )
    .map_err(|e| format!("write mobile settings accounts.json: {e}"))?;
    for id in [keep_id, victim_id] {
        cred_store
            .write(&account_service_name(id), id, br#"{"secret":"ok"}"#)
            .map_err(|e| format!("write credential {id}: {e}"))?;
    }
    store
        .upsert_account(keep_id, AccountKind::Gmail, "keep@gmail.com")
        .map_err(|e| format!("upsert keep account: {e}"))?;
    store
        .upsert_account(victim_id, AccountKind::Imap, "bye@icloud.com")
        .map_err(|e| format!("upsert victim account: {e}"))?;
    store
        .set_mailboxes(
            keep_id,
            &[Mailbox {
                path: "[Gmail]/All Mail".to_string(),
                role: Some(MailboxRole::All),
            }],
        )
        .map_err(|e| format!("set keep mailboxes: {e}"))?;
    store
        .set_mailboxes(
            victim_id,
            &[Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .map_err(|e| format!("set victim mailboxes: {e}"))?;
    store
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('vip@example.com', 'VIP', 1, 1, 1000)",
                [],
            )?;
            Ok(())
        })
        .map_err(|e| format!("seed vip contact: {e}"))?;
    store
        .apply_changes(
            keep_id,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                headers: vec![
                    RemoteHeader {
                        uid: 1,
                        remote_id: "gm-1".to_string(),
                        thread_id: Some("t-keep-imp".to_string()),
                        message_id: Some("<k-imp@ex>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Keep Imp".to_string(),
                        from: Some(Address {
                            name: Some("VIP".to_string()),
                            address: "vip@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "keep@gmail.com".to_string(),
                        }],
                        date: 6000,
                        flags: vec![],
                        labels: vec!["\\Inbox".to_string()],
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 2,
                        remote_id: "gm-2".to_string(),
                        thread_id: Some("t-keep-news".to_string()),
                        message_id: Some("<k-news@ex>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Keep News".to_string(),
                        from: Some(Address {
                            name: Some("News".to_string()),
                            address: "news@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "keep@gmail.com".to_string(),
                        }],
                        date: 5000,
                        flags: vec![],
                        labels: vec!["\\Inbox".to_string()],
                        is_list: Some(true),
                    },
                ],
                ..ApplyChangesBatch::default()
            },
            6000,
        )
        .map_err(|e| format!("seed keep headers: {e}"))?;
    store
        .apply_changes(
            victim_id,
            "INBOX",
            &ApplyChangesBatch {
                headers: vec![RemoteHeader {
                    uid: 1,
                    remote_id: "ic-1".to_string(),
                    thread_id: None,
                    message_id: Some("<b@ex>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Bye Thread".to_string(),
                    from: Some(Address {
                        name: Some("Bye".to_string()),
                        address: "b@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "bye@icloud.com".to_string(),
                    }],
                    date: 4000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            4000,
        )
        .map_err(|e| format!("seed victim headers: {e}"))?;

    let imp_key = normie_core::domain::thread_row_key(keep_id, "t-keep-imp");
    let news_key = normie_core::domain::thread_row_key(keep_id, "t-keep-news");

    let settings_path = tmp.dir.join("settings.json");
    let splits_path = tmp.dir.join("splits.json");
    let themes_dir = tmp.dir.join("themes");
    std::fs::create_dir_all(&themes_dir).map_err(|e| format!("create themes dir: {e}"))?;
    let store_check = store.clone();
    let badge_init = Arc::clone(&badge_sink) as Arc<dyn BadgeSink>;
    let notify_init = Arc::clone(&notify_sink) as Arc<dyn NotificationSink>;
    let cred_init = Arc::clone(&cred_store);
    let splits_init = splits_path.clone();
    let accounts_init = accounts_path.clone();
    let settings_init = settings_path.clone();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::with_config(
                store,
                Vec::new(),
                Appearance::default(),
                ColorMode::Dark,
                "normie".to_string(),
                Some(settings_init),
                themes_dir,
            )
            .expect("init mobile settings smoke NormieApp")
            .with_accounts(vec![
                Account {
                    id: keep_id.to_string(),
                    kind: AccountKind::Gmail,
                    email: "keep@gmail.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
                Account {
                    id: victim_id.to_string(),
                    kind: AccountKind::Imap,
                    email: "bye@icloud.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                },
            ])
            .with_accounts_path(accounts_init)
            .with_splits_path(splits_init)
            .with_credential_store(cred_init)
            .with_badge_sink(badge_init)
            .with_notification_sink(notify_init)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Appearance: Theme & Color Mode switch updates Reader CSS and persists
    rt.try_click("settings-open-btn")
        .map_err(|e| format!("open mobile Settings: {e}"))?;
    rt.try_click("settings-tab-appearance")
        .map_err(|e| format!("open Appearance tab: {e}"))?;
    if !overflow_warnings_excluding_split_measure(&rt).is_empty() {
        return Err("overflow warnings in mobile Settings -> Appearance".to_string());
    }
    rt.try_click("settings-mode-light")
        .map_err(|e| format!("click Light mode: {e}"))?;
    rt.try_click("theme-tile-catppuccin")
        .map_err(|e| format!("click Catppuccin theme: {e}"))?;

    // 2. Splits: toggle notifications and reorder
    rt.try_click("settings-tab-splits")
        .map_err(|e| format!("open Splits tab: {e}"))?;
    if !overflow_warnings_excluding_split_measure(&rt).is_empty() {
        return Err("overflow warnings in mobile Settings -> Splits".to_string());
    }
    rt.try_click("split-notify-newsletters")
        .map_err(|e| format!("toggle newsletters notify: {e}"))?;
    rt.try_click("split-notify-important")
        .map_err(|e| format!("toggle important notify: {e}"))?;
    rt.try_click("split-up-newsletters")
        .map_err(|e| format!("move newsletters up: {e}"))?;
    rt.try_click("split-up-newsletters")
        .map_err(|e| format!("move newsletters up twice: {e}"))?;
    let emitted = rt
        .state
        .on_arrived_threads_at(&[imp_key, news_key.clone()], 1_700_000_000_000);
    if emitted != 1
        || notify_sink.posted().len() != 1
        || notify_sink.posted()[0].thread_key != news_key
    {
        return Err("mobile Split notification toggles did not filter arrived threads".to_string());
    }

    // 3. Accounts: remove victim account and verify SQLite + accounts.json + Keychain + badge cleanup
    rt.try_click("settings-tab-accounts")
        .map_err(|e| format!("open Accounts tab: {e}"))?;
    rt.try_click(&format!("settings-account-remove-{victim_id}"))
        .map_err(|e| format!("tap Remove on victim account: {e}"))?;
    if !overflow_warnings_excluding_split_measure(&rt).is_empty() {
        return Err("overflow warnings in mobile Account removal confirmation".to_string());
    }
    rt.try_click(&format!("settings-account-remove-confirm-{victim_id}"))
        .map_err(|e| format!("confirm Remove victim account: {e}"))?;

    if rt.state.accounts.len() != 1 || badge_sink.latest() != Some(2) {
        return Err(
            "mobile Account removal did not update accounts or unread badge count".to_string(),
        );
    }
    if cred_store
        .read(&account_service_name(victim_id))
        .map_err(|e| format!("read cred store: {e}"))?
        .is_some()
    {
        return Err("mobile Account removal did not delete Keychain credential".to_string());
    }
    if read_accounts_file(&accounts_path)
        .map_err(|e| format!("read accounts.json: {e}"))?
        .iter()
        .any(|r| r.id == victim_id)
    {
        return Err("mobile Account removal did not remove entry from accounts.json".to_string());
    }
    let remaining_rows = store_check
        .unified_inbox(100)
        .map_err(|e| format!("query unified_inbox after removal: {e}"))?;
    if remaining_rows.iter().any(|r| r.account_id == victim_id) {
        return Err("mobile Account removal left threads in SQLite".to_string());
    }

    // Surface sync error on remaining account, redact tokens, and copy diagnostics (>= 44x44pt).
    rt.state.set_sync_status(
        keep_id,
        AccountSyncStatus::Error("OAuth failed Bearer smoke-secret-tok".to_string()),
    );
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    if !overflow_warnings_excluding_split_measure(&rt).is_empty() {
        return Err("overflow warnings in mobile Settings -> Accounts sync error".to_string());
    }
    if rt
        .find(&format!("settings-account-error-{keep_id}"))
        .is_none()
    {
        return Err("missing settings-account-error node on mobile Accounts".to_string());
    }
    let copy_btn_key = format!("settings-account-copy-error-{keep_id}");
    let (copy_rect, _) = rt
        .presented(&copy_btn_key)
        .ok_or_else(|| format!("missing presented rect for {copy_btn_key}"))?;
    if copy_rect[2] < 43.9 || copy_rect[3] < 43.9 {
        return Err(format!(
            "{copy_btn_key} smaller than 44x44pt: {}x{}",
            copy_rect[2], copy_rect[3]
        ));
    }
    rt.try_click(&copy_btn_key)
        .map_err(|e| format!("tap {copy_btn_key}: {e}"))?;
    rt.frame(1.0 / 60.0);
    let copied = rt
        .take_copy_request()
        .ok_or_else(|| "missing clipboard copy request after tapping Copy error".to_string())?;
    let copied_str: &str = &copied;
    if !copied_str.contains("<redacted>") || copied_str.contains("smoke-secret-tok") {
        return Err(format!("Copy error failed to redact token: {copied_str}"));
    }
    rt.state.set_sync_status(keep_id, AccountSyncStatus::Idle);

    // Close Settings -> check reordered Split pill strip & Reader CSS palette
    rt.try_click("settings-close-btn")
        .map_err(|e| format!("close Settings: {e}"))?;
    let news_x = rt
        .presented("split-tab-newsletters")
        .ok_or_else(|| "missing split-tab-newsletters".to_string())?
        .0[0];
    let imp_x = rt
        .presented("split-tab-important")
        .ok_or_else(|| "missing split-tab-important".to_string())?
        .0[0];
    if news_x >= imp_x {
        return Err(format!(
            "mobile Split reordering not reflected in top pill strip: news={news_x}, imp={imp_x}"
        ));
    }

    let first_row_key = format!(
        "row-{}-{}",
        rt.state.rows[0].account_id, rt.state.rows[0].thread_key
    );
    rt.try_click(&first_row_key)
        .map_err(|e| format!("open Reader after Theme switch: {e}"))?;
    rt.frame(1.0 / 60.0);
    let html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .ok_or_else(|| "missing Reader HTML snapshot".to_string())?;
    if !html.contains(":root { color-scheme: light; }") || !html.contains("background: #eff1f5;") {
        return Err("mobile Theme/ColorMode change did not update Reader CSS".to_string());
    }
    let persisted_settings = load_settings_or_default(&settings_path);
    if persisted_settings.theme != "catppuccin" || persisted_settings.color_mode != ColorMode::Light
    {
        return Err("mobile Settings did not persist theme/color_mode".to_string());
    }

    Ok(())
}

/// Verifies iPhone Duo closed outer-rail layout (`466x678`, `safe_right=80`) and unfolded
/// landscape two-pane Inbox + Reader (`890x626`) plus live fold/unfold transitions.
pub fn verify_iphone_duo_smoke() -> Result<(), String> {
    let tmp = TempSmokeDir::new()?;
    let store = Store::open(&tmp.db).map_err(|e| format!("open duo smoke store: {e}"))?;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .map_err(|e| format!("seed duo smoke store: {e}"))?;

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init duo smoke NormieApp")
        })
        .headless_runtime((466.0, 678.0), Env::new(true, 3.0));
    let outer_safe = [0.0, 80.0, 20.0, 0.0];
    rt.set_safe_area(outer_safe);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    if rt.find("two-pane-inbox").is_some() {
        return Err("Duo outer display must stay single-pane".to_string());
    }
    let (scroll_rect, _) = rt
        .presented("inbox-scroll")
        .ok_or_else(|| "missing Duo outer inbox-scroll".to_string())?;
    if scroll_rect[0] + scroll_rect[2] > 466.0 - outer_safe[1] + 0.5 {
        return Err(format!(
            "Duo outer inbox-scroll {scroll_rect:?} encroached on 80pt right rail"
        ));
    }

    rt.set_viewport((890.0, 626.0), 3.0);
    rt.set_safe_area([24.0, 0.0, 24.0, 0.0]);
    rt.frame(1.0 / 60.0);
    if rt.presented("two-pane-inbox").is_none() || rt.presented("two-pane-reader-empty").is_none() {
        return Err("Duo unfolded landscape must render two-pane Inbox + empty Reader".to_string());
    }

    let first_key = format!(
        "row-{}-{}",
        rt.state.rows[0].account_id, rt.state.rows[0].thread_key
    );
    rt.try_click(&first_key)
        .map_err(|e| format!("open Thread in Duo two-pane: {e}"))?;
    rt.frame(1.0 / 60.0);
    if rt.presented("two-pane-inbox").is_none() || rt.presented("two-pane-reader").is_none() {
        return Err("Duo two-pane did not show Inbox and Reader side-by-side".to_string());
    }

    // Live fold preserves open Reader in single-pane mode.
    rt.set_viewport((466.0, 678.0), 3.0);
    rt.set_safe_area(outer_safe);
    rt.frame(1.0 / 60.0);
    if rt.find("two-pane-inbox").is_some() || rt.presented("reader-root").is_none() {
        return Err("Duo fold did not collapse to single-pane Reader".to_string());
    }
    let warnings = overflow_warnings_excluding_split_measure(&rt);
    if !warnings.is_empty() {
        return Err(format!("Duo smoke overflow warnings: {warnings:?}"));
    }

    Ok(())
}
