//! iOS entry crate exporting Normie's C FFI view factory and scene/network lifecycle hooks
//! for Swift/UIKit hosting.

pub mod keychain;

use crate::keychain::IosKeychainCredentialStore;
use normie_app::app::{
    ExternalOAuthStarter, NormieApp, OutboxBgTaskHandler, ServerSearchCallback, app_spec,
    has_pending_immediate_outbox_items,
};
use normie_app::attachments::{IosAttachmentOps, RawMessageFetcher, register_ios_attachment_ops};
use normie_app::commands::color_scheme_of;
use normie_app::credentials::{StartupAccounts, load_startup_accounts};
use normie_app::reader::webview_ios::{
    IosWebViewOps, dispatch_bridge_message, dispatch_edge_back, dispatch_open_url,
    register_webview_ops,
};
use normie_app::reader::{LinkDecision, USER_BRIDGE_JS, classify_navigation_url};
use normie_app::shell::{
    BadgeSink, NOTIFICATION_THREAD_KEY_INFO, NotificationSink, RuneBadgeSink, RuneNotificationSink,
    ScheduledNotification, ScheduledNotificationSink, notify_arrived_threads,
    reconcile_scheduled_notifications, unread_badge_count,
};
use normie_core::config::load_settings_or_default;
use normie_core::credentials::{CredentialStore, CredentialStoreError};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::paths::{PathError, PathInputs, resolve_db_path, resolve_user_data_dir_for};
use normie_core::safe_storage::{AccountRecord, accounts_file_path};
use normie_core::splits::{SplitAccount, load_splits_file};
use normie_core::store::Store;
use normie_sync::accounts::{AccountManager, AccountManagerError, AccountVerifier};
use normie_sync::imap_provider::ImapProvider;
use normie_sync::oauth::{GoogleClientConfig, SignInRequiredCallback};
use normie_sync::provider::{FakeMailProvider, MailProvider};
use normie_sync::runtime::build_default_sync_runtime;
use normie_sync::scheduler::{
    MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent, SchedulerHandle,
};
use normie_sync::smtp::MailSendTransport;
use normie_sync::sync_engine::{AccountSyncStatus, SyncEngine, SyncEngineConfig, SyncObserver};
use rune::{App, AppHandle};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::watch;

const BACKGROUND_STOP_TIMEOUT: Duration = Duration::from_secs(2);

static INJECTED_USER_DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static INJECTED_USE_FAKE: AtomicBool = AtomicBool::new(false);
static INJECTED_GOOGLE_CLIENT: Mutex<Option<GoogleClientConfig>> = Mutex::new(None);
#[cfg(target_os = "ios")]
type OauthPresentFn = unsafe extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_char);
#[cfg(target_os = "ios")]
static OAUTH_PRESENT_HANDLER: Mutex<Option<OauthPresentFn>> = Mutex::new(None);
static ACTIVE_CONTROLLER: Mutex<Option<Arc<IosSyncController>>> = Mutex::new(None);
static PENDING_NOTIFICATION_TAPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// C callback signature registered by Swift to reconcile up to 64 future `Snooze` / `Reminder`
/// notifications in `UNUserNotificationCenter`.
pub type ScheduledReconcileFn = unsafe extern "C" fn(desired_json_utf8: *const std::ffi::c_char);

static SCHEDULED_RECONCILE_HANDLER: Mutex<Option<ScheduledReconcileFn>> = Mutex::new(None);

/// Live iOS [`ScheduledNotificationSink`] forwarding the 64-capped desired notification set to
/// Swift's `UNUserNotificationCenter` bridge.
#[derive(Debug, Default, Clone, Copy)]
pub struct IosScheduledNotificationSink;

impl ScheduledNotificationSink for IosScheduledNotificationSink {
    fn reconcile(&self, desired: &[ScheduledNotification]) {
        let handler = *SCHEDULED_RECONCILE_HANDLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(cb) = handler else {
            return;
        };
        let Ok(json) = serde_json::to_string(desired) else {
            return;
        };
        let Ok(cstr) = std::ffi::CString::new(json) else {
            return;
        };
        // SAFETY: `cb` is registered by Swift and synchronously copies `cstr` within this call.
        #[allow(unsafe_code)]
        unsafe {
            cb(cstr.as_ptr());
        }
    }
}

/// C callback signature registered by Swift to acquire/release a `UIApplication` background task
/// during the 5-second Undo Send `Outbox` window.
pub type OutboxBackgroundTaskFn = unsafe extern "C" fn(active: bool);

static OUTBOX_BG_TASK_HANDLER: Mutex<Option<OutboxBackgroundTaskFn>> = Mutex::new(None);

struct OutboxBgTaskBridge {
    active: AtomicBool,
    custom: Option<OutboxBgTaskHandler>,
}

impl OutboxBgTaskBridge {
    fn new(custom: Option<OutboxBgTaskHandler>) -> Self {
        Self {
            active: AtomicBool::new(false),
            custom,
        }
    }

    fn set_active(&self, want: bool) {
        let prev = self.active.swap(want, Ordering::AcqRel);
        if prev == want {
            return;
        }
        if let Some(ref cb) = self.custom {
            cb(want);
        } else if let Some(cb) = *OUTBOX_BG_TASK_HANDLER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            // SAFETY: `cb` is a thread-safe C callback registered by Swift's AppDelegate.
            #[allow(unsafe_code)]
            unsafe {
                cb(want)
            };
        }
    }

    fn mark_expired(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn as_normie_handler(self: &Arc<Self>) -> OutboxBgTaskHandler {
        let bridge = Arc::clone(self);
        Arc::new(move |active| bridge.set_active(active))
    }
}

fn has_pending_immediate_outbox(store: &Store) -> bool {
    store
        .list_outbox()
        .map(|items| has_pending_immediate_outbox_items(&items))
        .unwrap_or(false)
}

/// Errors returned while bootstrapping Normie's iOS runtime.
#[derive(Debug, Error)]
pub enum IosBootstrapError {
    #[error("failed to resolve iOS user-data directory: {0}")]
    Path(#[from] PathError),
    #[error("failed to initialize user-data directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to open or seed SQLite store: {0}")]
    Store(#[from] normie_core::store::StoreError),
    #[error("failed to initialize AccountManager: {0}")]
    AccountManager(#[from] AccountManagerError),
}

/// Configuration for [`bootstrap_app_with_controller`].
#[derive(Clone, Default)]
pub struct IosBootstrapConfig {
    pub user_data_dir: PathBuf,
    pub use_fake: bool,
    pub cred_store: Option<Arc<dyn CredentialStore>>,
    pub account_verifier: Option<Arc<dyn AccountVerifier>>,
    pub sync_runtime: Option<Arc<tokio::runtime::Runtime>>,
    pub outbox_bg_task_handler: Option<OutboxBgTaskHandler>,
    pub google_client: Option<GoogleClientConfig>,
    pub oauth_presenter: Option<ExternalOAuthStarter>,
    pub scheduled_notification_sink: Option<Arc<dyn ScheduledNotificationSink>>,
}

impl IosBootstrapConfig {
    /// Creates a real-mode iOS bootstrap configuration rooted at `user_data_dir`.
    pub fn new(user_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            user_data_dir: user_data_dir.into(),
            use_fake: false,
            cred_store: None,
            account_verifier: None,
            sync_runtime: None,
            outbox_bg_task_handler: None,
            google_client: None,
            oauth_presenter: None,
            scheduled_notification_sink: None,
        }
    }

    pub fn with_use_fake(mut self, use_fake: bool) -> Self {
        self.use_fake = use_fake;
        self
    }

    pub fn with_credential_store(mut self, cred_store: Arc<dyn CredentialStore>) -> Self {
        self.cred_store = Some(cred_store);
        self
    }

    pub fn with_account_verifier(mut self, verifier: Arc<dyn AccountVerifier>) -> Self {
        self.account_verifier = Some(verifier);
        self
    }

    pub fn with_sync_runtime(mut self, runtime: Arc<tokio::runtime::Runtime>) -> Self {
        self.sync_runtime = Some(runtime);
        self
    }

    pub fn with_outbox_bg_task_handler(mut self, handler: OutboxBgTaskHandler) -> Self {
        self.outbox_bg_task_handler = Some(handler);
        self
    }

    pub fn with_google_client(mut self, client: GoogleClientConfig) -> Self {
        self.google_client = Some(client);
        self
    }

    pub fn with_oauth_presenter(mut self, presenter: ExternalOAuthStarter) -> Self {
        self.oauth_presenter = Some(presenter);
        self
    }

    pub fn with_scheduled_notification_sink(
        mut self,
        sink: Arc<dyn ScheduledNotificationSink>,
    ) -> Self {
        self.scheduled_notification_sink = Some(sink);
        self
    }
}

/// Controls foreground IMAP `IDLE` + `CONDSTORE` sync and background pause/resume on iOS.
pub struct IosSyncController {
    use_fake: bool,
    store: Store,
    account_manager: Option<AccountManager>,
    runtime: Option<Arc<tokio::runtime::Runtime>>,
    app_handle: AppHandle<NormieApp>,
    smtp_router: Option<Arc<MapSmtpRouter>>,
    scheduler_handle: Arc<Mutex<Option<SchedulerHandle>>>,
    paused: Arc<AtomicBool>,
    bg_task_bridge: Arc<OutboxBgTaskBridge>,
}

impl IosSyncController {
    /// Returns whether foreground sync is currently paused (backgrounded).
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Returns the number of active live `SyncEngine` tasks.
    pub fn active_sync_count(&self) -> usize {
        self.account_manager
            .as_ref()
            .map_or(0, AccountManager::active_sync_count)
    }

    /// Returns the attached [`AccountManager`], if running in real-account mode.
    pub fn account_manager(&self) -> Option<&AccountManager> {
        self.account_manager.as_ref()
    }

    /// Returns the shared [`MapSmtpRouter`], if running in real-account mode.
    pub fn smtp_router(&self) -> Option<&Arc<MapSmtpRouter>> {
        self.smtp_router.as_ref()
    }

    /// Returns the shared Tokio sync runtime, if running in real-account mode.
    pub fn runtime(&self) -> Option<&Arc<tokio::runtime::Runtime>> {
        self.runtime.as_ref()
    }

    /// Returns the injected [`GoogleClientConfig`], if configured.
    pub fn google_client(&self) -> Option<GoogleClientConfig> {
        self.account_manager
            .as_ref()
            .and_then(AccountManager::google_client)
    }

    /// Completes an in-flight external Gmail OAuth flow (from Swift `ASWebAuthenticationSession`).
    pub fn complete_gmail_oauth(&self, result: Result<&str, &str>) {
        let owned: Result<String, String> = result.map(str::to_string).map_err(str::to_string);
        self.app_handle.update(move |app, _| {
            let res = owned.as_deref().map_err(String::as_str);
            app.complete_external_gmail_oauth(res);
        });
    }

    /// Pauses live foreground IMAP `IDLE` connections when entering background, keeping the
    /// `Outbox` scheduler alive while an immediate Undo Send window is active.
    pub fn pause_foreground_sync(&self) {
        self.paused.store(true, Ordering::SeqCst);
        self.app_handle.update(|app, _| {
            let _ = app.flush_composer_draft();
            let _ = app.reconcile_scheduled_notifications();
            for status in app.sync_states.values_mut() {
                if matches!(status, AccountSyncStatus::Syncing) {
                    *status = AccountSyncStatus::Idle;
                }
            }
            app.version = app.version.wrapping_add(1);
        });
        if self.use_fake {
            return;
        }
        if let Some(rt) = &self.runtime {
            if let Some(mgr) = &self.account_manager {
                let engines = mgr.active_engines();
                for engine in engines {
                    let has_dirty_drafts = !self
                        .store
                        .drafts_to_sync(engine.account_id())
                        .unwrap_or_default()
                        .is_empty();
                    if has_dirty_drafts {
                        rt.block_on(async {
                            let _ =
                                tokio::time::timeout(BACKGROUND_STOP_TIMEOUT, engine.sync_drafts())
                                    .await;
                        });
                    }
                }
                rt.block_on(async {
                    let _ =
                        tokio::time::timeout(BACKGROUND_STOP_TIMEOUT, mgr.stop_all_syncs()).await;
                });
            }
            if has_pending_immediate_outbox(&self.store) {
                self.bg_task_bridge.set_active(true);
            } else {
                self.bg_task_bridge.set_active(false);
                let sched = self
                    .scheduler_handle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(handle) = sched {
                    rt.block_on(async {
                        let _ = tokio::time::timeout(BACKGROUND_STOP_TIMEOUT, handle.stop()).await;
                    });
                }
            }
        }
    }

    /// Stops paused background `Outbox` delivery when UIKit's background task expiration handler
    /// fires, preserving queued SQLite `Outbox` items for the next refresh or launch.
    pub fn handle_outbox_background_task_expired(&self) {
        self.bg_task_bridge.mark_expired();
        if !self.is_paused() {
            return;
        }
        let sched = self
            .scheduler_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let (Some(rt), Some(handle)) = (&self.runtime, sched) {
            rt.block_on(async {
                let _ = tokio::time::timeout(BACKGROUND_STOP_TIMEOUT, handle.stop()).await;
            });
        }
    }

    /// Resumes live foreground IMAP `IDLE` + `CONDSTORE` sync and the scheduler when the app
    /// returns to the foreground (`sceneWillEnterForeground`).
    pub fn resume_foreground_sync(&self) {
        self.paused.store(false, Ordering::SeqCst);
        if self.use_fake {
            return;
        }
        let (Some(rt), Some(mgr)) = (&self.runtime, &self.account_manager) else {
            return;
        };
        let records = mgr.list_records();
        start_sync_for_records(rt, mgr, &records, &self.app_handle);

        let mut sched_guard = self
            .scheduler_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref sched) = *sched_guard {
            sched.notify();
        } else if let Some(router) = &self.smtp_router {
            let sched = spawn_scheduler(
                &self.store,
                Arc::clone(router),
                mgr,
                &self.app_handle,
                rt,
                Arc::clone(&self.paused),
                Arc::clone(&self.scheduler_handle),
                Arc::clone(&self.bg_task_bridge),
            );
            let notifier = sched.notifier();
            *sched_guard = Some(sched);
            self.app_handle.update(move |app, _| {
                app.outbox_notifier = Some(notifier);
            });
        }
        drop(sched_guard);

        self.app_handle.update(|app, _| {
            let _ = app.refresh_inbox();
            app.refresh_outbox();
        });
    }

    /// Updates offline reachability status on [`NormieApp`] and triggers a sync check when online.
    pub fn set_network_offline(&self, offline: bool) {
        self.app_handle.update(move |app, _| {
            let was_offline = app.network_offline;
            app.set_network_offline(offline);
            if was_offline && !offline {
                app.check_for_new_mail();
            }
        });
    }

    /// Deep-links a tapped notification's `Thread` straight to the Reader and wakes the UI.
    pub fn handle_notification_tap(&self, thread_key: &str) {
        let key = thread_key.to_string();
        self.app_handle.open();
        self.app_handle.update(move |app, tx| {
            app.on_notification_clicked(&key, Some(tx));
        });
    }
}

/// Buffers a cold-launch notification tap arriving before [`bootstrap_app`] /
/// [`normie_ios_create_view`] has initialized [`NormieApp`].
pub fn queue_cold_notification_tap(thread_key: &str) {
    let mut guard = PENDING_NOTIFICATION_TAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.push(thread_key.to_string());
}

#[cfg(any(debug_assertions, test))]
fn route_notification_tap(thread_key: &str) {
    if let Some(controller) = active_controller() {
        controller.handle_notification_tap(thread_key);
    } else {
        queue_cold_notification_tap(thread_key);
    }
}

fn install_notification_routing(handle: &AppHandle<NormieApp>) {
    let queued: Vec<String> = {
        let mut guard = PENDING_NOTIFICATION_TAPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    };
    for key in queued {
        handle.open();
        handle.update(move |app, tx| {
            app.on_notification_clicked(&key, Some(tx));
        });
    }
    if rune_notify::available() {
        let click_handle = handle.clone();
        rune_notify::on_click(move |click| {
            let Some(thread_key) = click.get(NOTIFICATION_THREAD_KEY_INFO) else {
                return;
            };
            let key = thread_key.to_string();
            click_handle.open();
            click_handle.update(move |app, tx| {
                app.on_notification_clicked(&key, Some(tx));
            });
        });
    }
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init supplies runtime state")
}

/// Injects the app-container user-data directory before [`normie_ios_create_view`] runs.
pub fn set_user_data_dir(path: PathBuf) {
    let mut slot = INJECTED_USER_DATA_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some(path);
}

/// Configures whether [`normie_ios_create_view`] / [`bootstrap_app`] launches in fake-data mode.
pub fn set_use_fake(use_fake: bool) {
    INJECTED_USE_FAKE.store(use_fake, Ordering::SeqCst);
}

/// Returns `true` if fake-data mode was requested via [`set_use_fake`], `--fake`, or `NORMIE_PROVIDER=fake`.
pub fn is_fake_mode_requested() -> bool {
    INJECTED_USE_FAKE.load(Ordering::SeqCst)
        || std::env::args().any(|a| a == "--fake")
        || std::env::var("NORMIE_PROVIDER")
            .map(|v| v == "fake")
            .unwrap_or(false)
}

/// Returns the injected iOS user-data directory, or falls back to
/// `<HOME>/Library/Application Support/normie`.
pub fn resolve_ios_user_data_dir() -> Result<PathBuf, PathError> {
    let injected = INJECTED_USER_DATA_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some(dir) = injected {
        return Ok(dir);
    }
    let inputs = PathInputs::from_env(is_fake_mode_requested());
    resolve_user_data_dir_for(&inputs, "ios")
}

fn start_sync_for_records(
    rt: &tokio::runtime::Runtime,
    mgr: &AccountManager,
    records: &[AccountRecord],
    app_handle: &AppHandle<NormieApp>,
) {
    for rec in records {
        let acct = rec.to_account();
        if acct.status != AccountStatus::Connected || acct.kind == AccountKind::Fake {
            continue;
        }
        let mut eng_cfg = SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
        if !acct.identities.is_empty() {
            eng_cfg.identities = acct.identities.into_iter().map(|i| i.address).collect();
        }
        let observer = NormieApp::sync_observer_for_app(app_handle.clone());
        if let Err(err) = rt.block_on(mgr.start_sync_for_record(rec, eng_cfg, observer, None)) {
            let acct_id = acct.id;
            let msg = err.to_string();
            app_handle.update(move |app, _| {
                app.set_sync_status(&acct_id, AccountSyncStatus::Error(msg));
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_scheduler(
    store: &Store,
    smtp_router: Arc<MapSmtpRouter>,
    mgr: &AccountManager,
    app_handle: &AppHandle<NormieApp>,
    rt: &tokio::runtime::Runtime,
    paused: Arc<AtomicBool>,
    sched_slot: Arc<Mutex<Option<SchedulerHandle>>>,
    bg_task_bridge: Arc<OutboxBgTaskBridge>,
) -> SchedulerHandle {
    let _guard = rt.enter();
    let sched_app_handle = app_handle.clone();
    let mgr_replay = mgr.clone();
    let store_cb = store.clone();
    let rt_handle_cb = rt.handle().clone();
    let scheduler = Scheduler::new(store.clone(), smtp_router, SchedulerConfig::default())
        .with_event_callback(Arc::new(move |ev| {
            let is_outbox_done = matches!(
                ev,
                SchedulerEvent::OutboxSent { .. } | SchedulerEvent::OutboxFailed { .. }
            );
            sched_app_handle.update(move |app, _| match ev {
                SchedulerEvent::SnoozeWoke { .. } => {
                    let _ = app.refresh_inbox();
                    app.pending_status = app.store.pending_status().unwrap_or_default();
                }
                SchedulerEvent::ReminderFired {
                    account_id,
                    thread_key,
                } => {
                    app.on_reminder_fired(&account_id, &thread_key);
                }
                SchedulerEvent::OutboxSent { .. }
                | SchedulerEvent::OutboxRetrying { .. }
                | SchedulerEvent::OutboxFailed { .. } => {
                    app.refresh_outbox();
                }
            });
            if is_outbox_done && !has_pending_immediate_outbox(&store_cb) {
                bg_task_bridge.set_active(false);
                if paused.load(Ordering::SeqCst) {
                    let handle_opt = sched_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    if let Some(handle) = handle_opt {
                        rt_handle_cb.spawn(async move {
                            let _ =
                                tokio::time::timeout(BACKGROUND_STOP_TIMEOUT, handle.stop()).await;
                        });
                    }
                }
            }
        }))
        .with_replay_callback(Arc::new(move |account_id| {
            mgr_replay.trigger_replay(account_id);
        }))
        .with_sent_appender(Arc::new(mgr.clone()));
    Arc::new(scheduler).spawn()
}

fn default_ios_credential_store() -> Arc<dyn CredentialStore> {
    #[cfg(target_vendor = "apple")]
    {
        Arc::new(IosKeychainCredentialStore::system())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        Arc::new(normie_core::credentials::InMemoryCredentialStore::new())
    }
}

/// Bootstraps Normie's iOS [`App<NormieApp>`] and returns its [`IosSyncController`] seam.
pub fn bootstrap_app_with_controller(
    config: IosBootstrapConfig,
) -> Result<(App<NormieApp>, Arc<IosSyncController>), IosBootstrapError> {
    let user_data_dir = &config.user_data_dir;
    std::fs::create_dir_all(user_data_dir)?;
    let inputs = PathInputs {
        normie_user_data: Some(user_data_dir.to_path_buf()),
        use_fake: config.use_fake,
        ..PathInputs::default()
    };
    let db_path = resolve_db_path(user_data_dir, &inputs);
    let settings_path = user_data_dir.join("settings.json");
    let splits_path = user_data_dir.join("splits.json");
    let snippets_path = user_data_dir.join("snippets.json");
    let keymap_path = user_data_dir.join("keymap.json");
    let user_themes_dir = user_data_dir.join("themes");
    let settings = load_settings_or_default(&settings_path);
    let store = Store::open(&db_path)?;

    let app = App::new(app_spec(placeholder_init)).on_rest(normie_app::app::on_rest);
    let handle = app.handle();
    handle.set_color_scheme(color_scheme_of(settings.color_mode));
    let initial_families = settings.appearance.font_families();
    let font_handle = handle.clone();
    font_handle.update(move |_state, tx| {
        tx.set_font_families(initial_families.0, initial_families.1);
    });
    let init_handle = handle.clone();
    let accounts_path = accounts_file_path(user_data_dir);
    let attachment_staging_dir = user_data_dir.join("composer-attachments");
    let bg_task_bridge = Arc::new(OutboxBgTaskBridge::new(config.outbox_bg_task_handler));
    let outbox_bg_handler = bg_task_bridge.as_normie_handler();
    let scheduled_notification_sink: Arc<dyn ScheduledNotificationSink> = config
        .scheduled_notification_sink
        .unwrap_or_else(|| Arc::new(IosScheduledNotificationSink));

    if config.use_fake {
        seed_fake_store_if_empty(&store, FakeSeedOptions::default())?;
        let providers: Vec<Box<dyn MailProvider>> = vec![Box::new(
            FakeMailProvider::gmail("me@example.com").with_account_id("fake:me@example.com"),
        )];
        let accounts = vec![Account {
            id: "fake:me@example.com".to_string(),
            kind: AccountKind::Fake,
            email: "me@example.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        }];
        let cred_store = config
            .cred_store
            .unwrap_or_else(|| Arc::new(normie_core::credentials::InMemoryCredentialStore::new()));
        let controller = Arc::new(IosSyncController {
            use_fake: true,
            store: store.clone(),
            account_manager: None,
            runtime: None,
            app_handle: handle,
            smtp_router: None,
            scheduler_handle: Arc::new(Mutex::new(None)),
            paused: Arc::new(AtomicBool::new(false)),
            bg_task_bridge,
        });
        let configured = app.init(move || {
            let mut normie = NormieApp::with_config(
                store,
                providers,
                settings.appearance,
                settings.color_mode,
                settings.theme,
                Some(settings_path),
                user_themes_dir,
            )
            .expect("failed to load Unified Inbox from SQLite")
            .with_accounts(accounts)
            .with_accounts_path(accounts_path)
            .with_attachment_staging_dir(attachment_staging_dir)
            .with_credential_store(cred_store)
            .with_outbox_bg_task_handler(outbox_bg_handler)
            .with_scheduled_notification_sink(scheduled_notification_sink)
            .with_app_handle(init_handle)
            .with_keymap_path(keymap_path.clone())
            .with_splits_path(splits_path)
            .with_snippets_path(snippets_path);
            normie.reload_keymap_from_path(&keymap_path);
            normie
        });
        install_notification_routing(&controller.app_handle);
        return Ok((configured, controller));
    }

    let cred_store = config
        .cred_store
        .unwrap_or_else(default_ios_credential_store);
    let startup_accounts: StartupAccounts =
        load_startup_accounts(user_data_dir, cred_store.as_ref());
    let mgr = AccountManager::new(user_data_dir, Arc::clone(&cred_store), store.clone())?;
    if let Some(ref client) = config.google_client {
        mgr.set_google_client(Some(client.clone()));
    }
    let sync_rt = match config.sync_runtime {
        Some(rt) => rt,
        None => Arc::new(build_default_sync_runtime()?),
    };
    let smtp_router = Arc::new(MapSmtpRouter::new());
    mgr.set_smtp_router(Arc::clone(&smtp_router));

    let paused = Arc::new(AtomicBool::new(false));
    let scheduler_slot: Arc<Mutex<Option<SchedulerHandle>>> = Arc::new(Mutex::new(None));
    start_sync_for_records(&sync_rt, &mgr, &startup_accounts.records, &handle);
    let sched_handle = spawn_scheduler(
        &store,
        Arc::clone(&smtp_router),
        &mgr,
        &handle,
        &sync_rt,
        Arc::clone(&paused),
        Arc::clone(&scheduler_slot),
        Arc::clone(&bg_task_bridge),
    );
    let outbox_notifier = sched_handle.notifier();
    *scheduler_slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sched_handle);

    let server_searcher: ServerSearchCallback = {
        let rt_handle = sync_rt.handle().clone();
        let mgr_search = mgr.clone();
        let app_handle = handle.clone();
        Arc::new(move |query, account_filter, generation| {
            let mgr_search = mgr_search.clone();
            let app_handle = app_handle.clone();
            rt_handle.spawn(async move {
                let result = mgr_search
                    .search_server(&query, account_filter.as_deref())
                    .await;
                app_handle.update(move |app, _| {
                    app.finish_server_search(generation, result);
                });
            });
        })
    };
    let attachment_fetcher: RawMessageFetcher = {
        let rt_handle = sync_rt.handle().clone();
        let mgr_fetch = mgr.clone();
        Arc::new(move |account_id, mailbox, uid| {
            let mgr_fetch = mgr_fetch.clone();
            let account_id = account_id.to_string();
            let mailbox = mailbox.to_string();
            rt_handle.block_on(async move {
                mgr_fetch
                    .fetch_message_raw(&account_id, &mailbox, uid)
                    .await
            })
        })
    };
    let replay_requester = {
        let mgr_req = mgr.clone();
        Arc::new(move |account_id: &str| mgr_req.trigger_replay(account_id))
            as Arc<dyn Fn(&str) + Send + Sync>
    };
    let drafts_requester = {
        let mgr_req = mgr.clone();
        Arc::new(move |account_id: &str| mgr_req.trigger_drafts(account_id))
            as Arc<dyn Fn(&str) + Send + Sync>
    };
    let sync_requester = {
        let mgr_req = mgr.clone();
        Arc::new(move || mgr_req.trigger_sync_all()) as normie_app::app::SyncRequester
    };

    let controller = Arc::new(IosSyncController {
        use_fake: false,
        store: store.clone(),
        account_manager: Some(mgr.clone()),
        runtime: Some(Arc::clone(&sync_rt)),
        app_handle: handle,
        smtp_router: Some(smtp_router),
        scheduler_handle: scheduler_slot,
        paused,
        bg_task_bridge,
    });

    let verifier_override = config.account_verifier;
    let google_client_override = config.google_client;
    let oauth_presenter_override = config.oauth_presenter;
    let startup_records = startup_accounts.records.clone();
    let configured = app.init(move || {
        let mut normie = NormieApp::with_config(
            store,
            Vec::new(),
            settings.appearance,
            settings.color_mode,
            settings.theme,
            Some(settings_path),
            user_themes_dir,
        )
        .expect("failed to load Unified Inbox from SQLite")
        .with_accounts(startup_accounts.accounts)
        .with_accounts_path(accounts_path)
        .with_account_records(startup_records)
        .with_sign_in_errors(startup_accounts.sign_in_errors)
        .with_credential_store(cred_store)
        .with_account_manager(mgr)
        .with_sync_runtime(sync_rt)
        .with_server_searcher(server_searcher)
        .with_attachment_fetcher(attachment_fetcher)
        .with_attachment_staging_dir(attachment_staging_dir)
        .with_outbox_notifier(outbox_notifier)
        .with_outbox_bg_task_handler(outbox_bg_handler)
        .with_scheduled_notification_sink(scheduled_notification_sink)
        .with_replay_requester(replay_requester)
        .with_drafts_requester(drafts_requester)
        .with_sync_requester(sync_requester)
        .with_app_handle(init_handle)
        .with_keymap_path(keymap_path.clone())
        .with_splits_path(splits_path)
        .with_snippets_path(snippets_path);
        if let Some(verifier) = verifier_override {
            normie = normie.with_account_verifier(verifier);
        }
        if let Some(client) = google_client_override {
            normie = normie.with_google_client(client);
        }
        if let Some(presenter) = oauth_presenter_override {
            normie = normie.with_external_oauth_starter(presenter);
        }
        normie.reload_keymap_from_path(&keymap_path);
        normie
    });

    install_notification_routing(&controller.app_handle);
    Ok((configured, controller))
}

/// Bootstraps Normie's fake-seeded [`App<NormieApp>`] inside `user_data_dir` (Simulator/demo mode).
pub fn bootstrap_fake_app(user_data_dir: &Path) -> Result<App<NormieApp>, IosBootstrapError> {
    let (app, _controller) =
        bootstrap_app_with_controller(IosBootstrapConfig::new(user_data_dir).with_use_fake(true))?;
    Ok(app)
}

/// Injects the Google iOS OAuth public client before [`normie_ios_create_view`] runs.
pub fn set_google_oauth_client(client: Option<GoogleClientConfig>) {
    let mut slot = INJECTED_GOOGLE_CLIENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = client;
}

#[cfg(target_os = "ios")]
fn build_c_oauth_presenter() -> Option<ExternalOAuthStarter> {
    let handler = *OAUTH_PRESENT_HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cb = handler?;
    Some(Arc::new(move |auth_url: &str, callback_scheme: &str| {
        let c_url = std::ffi::CString::new(auth_url)
            .map_err(|_| "authorization URL contains interior NUL byte".to_string())?;
        let c_scheme = std::ffi::CString::new(callback_scheme)
            .map_err(|_| "callback URL scheme contains interior NUL byte".to_string())?;
        // SAFETY: `cb` is registered by Swift and synchronously copies both NUL-terminated strings.
        unsafe { cb(c_url.as_ptr(), c_scheme.as_ptr()) };
        Ok(())
    }))
}

/// Bootstraps Normie's [`App<NormieApp>`] inside `user_data_dir`, honoring [`is_fake_mode_requested`].
pub fn bootstrap_app(user_data_dir: &Path) -> Result<App<NormieApp>, IosBootstrapError> {
    let use_fake = is_fake_mode_requested();
    let mut cfg = IosBootstrapConfig::new(user_data_dir).with_use_fake(use_fake);
    if let Some(client) = INJECTED_GOOGLE_CLIENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        cfg = cfg.with_google_client(client);
    }
    #[cfg(target_os = "ios")]
    if let Some(presenter) = build_c_oauth_presenter() {
        cfg = cfg.with_oauth_presenter(presenter);
    }
    let (app, controller) = bootstrap_app_with_controller(cfg)?;
    *ACTIVE_CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(controller);
    Ok(app)
}

/// Returns the active [`IosSyncController`] installed by [`bootstrap_app`] / [`normie_ios_create_view`].
pub fn active_controller() -> Option<Arc<IosSyncController>> {
    ACTIVE_CONTROLLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Sets Normie's iOS user-data directory from a UTF-8 C string before view creation.
///
/// # Safety
/// `path_utf8` must be null or point to a valid NUL-terminated UTF-8 C string for the
/// duration of this call.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_set_user_data_dir(path_utf8: *const std::ffi::c_char) {
    if path_utf8.is_null() {
        return;
    }
    // SAFETY: caller guarantees `path_utf8` is a valid NUL-terminated C string for this call.
    if let Ok(path_str) = unsafe { std::ffi::CStr::from_ptr(path_utf8) }.to_str()
        && !path_str.is_empty()
    {
        set_user_data_dir(PathBuf::from(path_str));
    }
}

/// Configures fake-data mode before [`normie_ios_create_view`] runs (e.g. when `--fake` is passed).
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_set_use_fake(use_fake: bool) {
    set_use_fake(use_fake);
}

/// Creates the root Normie `RuneView *` (`UIView *`, +1 retained) on the UIKit main thread.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_create_view() -> *mut std::ffi::c_void {
    let user_data_dir =
        resolve_ios_user_data_dir().expect("failed to resolve iOS user-data directory");
    let app = bootstrap_app(&user_data_dir).expect("failed to bootstrap Normie iOS app");
    rune::ios::view_app(app)
}

/// Pauses live IMAP `IDLE` sync when the scene enters the background.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_scene_did_enter_background() {
    if let Some(controller) = active_controller() {
        controller.pause_foreground_sync();
    }
}

/// Resumes live IMAP `IDLE` + `CONDSTORE` sync when the scene enters the foreground.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_scene_will_enter_foreground() {
    if let Some(controller) = active_controller() {
        controller.resume_foreground_sync();
    }
}

/// Updates network reachability (`offline == true` when `NWPathMonitor` reports unsatisfied).
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_set_network_offline(offline: bool) {
    if let Some(controller) = active_controller() {
        controller.set_network_offline(offline);
    }
}

/// Registers the Swift `WKWebView` bridge implementation used by Reader `NativeView`.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_register_webview_ops(ops: IosWebViewOps) {
    register_webview_ops(ops);
}

/// Registers the Swift attachment preview/share implementation (`QLPreviewController` / `UIActivityViewController`).
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_register_attachment_ops(ops: IosAttachmentOps) {
    register_ios_attachment_ops(ops);
}

/// Returns a static NUL-terminated UTF-8 pointer to [`USER_BRIDGE_JS`].
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_reader_user_bridge_js() -> *const std::ffi::c_char {
    static JS_CSTR: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
    JS_CSTR
        .get_or_init(|| {
            std::ffi::CString::new(USER_BRIDGE_JS)
                .expect("USER_BRIDGE_JS must not contain interior NUL")
        })
        .as_ptr()
}

/// Link navigation decision returned across the C FFI by [`normie_ios_classify_url`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormieIosUrlAction {
    AllowInitialAboutBlank = 0,
    OpenExternally = 1,
    BlockAndLog = 2,
}

/// Evaluates Normie's Reader link policy for `url_utf8`.
///
/// # Safety
/// `url_utf8` must be null or a valid NUL-terminated UTF-8 C string for the duration of this call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_classify_url(
    url_utf8: *const std::ffi::c_char,
    is_initial_about_blank: bool,
) -> NormieIosUrlAction {
    if url_utf8.is_null() {
        return NormieIosUrlAction::BlockAndLog;
    }
    // SAFETY: caller guarantees `url_utf8` is a valid NUL-terminated C string for this call.
    let Ok(url) = unsafe { std::ffi::CStr::from_ptr(url_utf8) }.to_str() else {
        return NormieIosUrlAction::BlockAndLog;
    };
    match classify_navigation_url(url, is_initial_about_blank) {
        LinkDecision::AllowInitialAboutBlank => NormieIosUrlAction::AllowInitialAboutBlank,
        LinkDecision::OpenExternally => NormieIosUrlAction::OpenExternally,
        LinkDecision::BlockAndLog => NormieIosUrlAction::BlockAndLog,
    }
}

/// Delivers a `WKScriptMessageHandler` (`normie`) JSON payload from Swift to Rust.
///
/// # Safety
/// `json_utf8` must be null or a valid NUL-terminated UTF-8 C string for the duration of this call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_webview_on_message(
    ctx_id: u64,
    json_utf8: *const std::ffi::c_char,
) {
    if json_utf8.is_null() {
        return;
    }
    // SAFETY: caller guarantees `json_utf8` is a valid NUL-terminated C string for this call.
    if let Ok(json) = unsafe { std::ffi::CStr::from_ptr(json_utf8) }.to_str() {
        dispatch_bridge_message(ctx_id, json);
    }
}

/// Delivers an external link tap from Swift `WKNavigationDelegate` / `WKUIDelegate` to Rust.
///
/// # Safety
/// `url_utf8` must be null or a valid NUL-terminated UTF-8 C string for the duration of this call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_webview_on_open_url(
    ctx_id: u64,
    url_utf8: *const std::ffi::c_char,
) {
    if url_utf8.is_null() {
        return;
    }
    // SAFETY: caller guarantees `url_utf8` is a valid NUL-terminated C string for this call.
    if let Ok(url) = unsafe { std::ffi::CStr::from_ptr(url_utf8) }.to_str() {
        dispatch_open_url(ctx_id, url);
    }
}

/// Delivers a left-edge swipe back gesture over `WKWebView` from Swift to Rust.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_webview_on_edge_back(ctx_id: u64) {
    dispatch_edge_back(ctx_id);
}

/// Simulator selftest helper: opens the first Inbox `Thread` in the Reader.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_open_first_thread() -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    controller.app_handle.update(|app, tx| {
        let _ = app.open_thread_at(0, Some(tx));
    });
    true
}

/// Simulator selftest helper: closes the active Reader.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_close_reader() -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    controller.app_handle.update(|app, tx| {
        app.close_reader(Some(tx));
    });
    true
}

/// Simulator selftest helper: unlocks remote images for the open `Thread`.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_load_images() -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    controller.app_handle.update(|app, _| {
        let _ = app.load_reader_images(false);
    });
    true
}

/// Simulator selftest helper: switches `Theme` and `ColorMode`.
///
/// # Safety
/// `theme_utf8` must be null or a valid NUL-terminated UTF-8 C string for the duration of this call.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_selftest_set_theme(
    theme_utf8: *const std::ffi::c_char,
    dark: bool,
) -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    if theme_utf8.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `theme_utf8` is a valid NUL-terminated C string for this call.
    let Ok(theme) = unsafe { std::ffi::CStr::from_ptr(theme_utf8) }.to_str() else {
        return false;
    };
    let theme_owned = theme.to_string();
    let mode = if dark {
        normie_core::config::ColorMode::Dark
    } else {
        normie_core::config::ColorMode::Light
    };
    controller.app_handle.update(move |app, tx| {
        app.choose_theme(&theme_owned, mode, dark, Some(tx));
    });
    true
}

/// Simulator selftest helper: opens or closes the mobile Reader `More` sheet.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_set_more_sheet(open: bool) -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    controller.app_handle.update(move |app, tx| {
        if open {
            app.open_reader_more(Some(tx));
        } else {
            app.close_reader_more(Some(tx));
        }
    });
    true
}

/// Registers the Swift `UIApplication.beginBackgroundTask` bridge callback for protecting the
/// 5-second Undo Send `Outbox` window across app backgrounding.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_set_outbox_background_task_handler(
    handler: Option<OutboxBackgroundTaskFn>,
) {
    *OUTBOX_BG_TASK_HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
}

/// Notifies Rust that the OS `UIBackgroundTask` expiration handler fired so paused background
/// `Outbox` delivery stops cleanly while preserving SQLite `Outbox` rows.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_outbox_background_task_expired() {
    if let Some(controller) = active_controller() {
        controller.handle_outbox_background_task_expired();
    }
}
#[cfg(target_os = "ios")]
unsafe fn cstr_opt(ptr: *const std::ffi::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `ptr` is valid and NUL-terminated for the duration of the FFI call.
    unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Injects the Google iOS OAuth public client (`client_id` and/or `reversed_scheme`) from
/// `Info.plist` before [`normie_ios_create_view`] runs.
///
/// # Safety
/// Both pointers must be null or valid NUL-terminated UTF-8 C strings for the duration of this call.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_set_google_oauth_client(
    client_id_utf8: *const std::ffi::c_char,
    reversed_scheme_utf8: *const std::ffi::c_char,
) {
    // SAFETY: pointers checked for null and read synchronously within call lifetime.
    let client_id = unsafe { cstr_opt(client_id_utf8) };
    // SAFETY: pointers checked for null and read synchronously within call lifetime.
    let reversed_scheme = unsafe { cstr_opt(reversed_scheme_utf8) };
    let parsed = match (client_id, reversed_scheme) {
        (Some(cid), scheme) => GoogleClientConfig::ios_public(cid, scheme).ok(),
        (None, Some(scheme)) => GoogleClientConfig::from_ios_reversed_scheme(scheme).ok(),
        (None, None) => None,
    };
    set_google_oauth_client(parsed);
}

/// Registers the Swift handler that presents `ASWebAuthenticationSession`.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_register_oauth_handler(handler: Option<OauthPresentFn>) {
    let mut slot = OAUTH_PRESENT_HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = handler;
}

/// Delivers the `ASWebAuthenticationSession` callback URL (or error message) back to Rust.
///
/// # Safety
/// Both pointers must be null or valid NUL-terminated UTF-8 C strings for the duration of this call.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_complete_gmail_oauth(
    callback_url_utf8: *const std::ffi::c_char,
    error_utf8: *const std::ffi::c_char,
) {
    let Some(controller) = active_controller() else {
        return;
    };
    // SAFETY: pointers checked for null and read synchronously within call lifetime.
    if let Some(url) = unsafe { cstr_opt(callback_url_utf8) } {
        controller.complete_gmail_oauth(Ok(&url));
        return;
    }
    // SAFETY: pointers checked for null and read synchronously within call lifetime.
    let err = unsafe { cstr_opt(error_utf8) }
        .unwrap_or_else(|| "Google sign-in did not complete.".to_string());
    controller.complete_gmail_oauth(Err(&err));
}

/// Configuration for [`run_background_refresh`].
#[derive(Clone, Default)]
pub struct BackgroundRefreshConfig {
    pub user_data_dir: PathBuf,
    pub cred_store: Option<Arc<dyn CredentialStore>>,
    pub sync_runtime: Option<Arc<tokio::runtime::Runtime>>,
    pub google_client: Option<GoogleClientConfig>,
    pub notification_sink: Option<Arc<dyn NotificationSink>>,
    pub badge_sink: Option<Arc<dyn BadgeSink>>,
    pub scheduled_notification_sink: Option<Arc<dyn ScheduledNotificationSink>>,
    pub now_ms: Option<i64>,
}

impl BackgroundRefreshConfig {
    pub fn new(user_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            user_data_dir: user_data_dir.into(),
            ..Self::default()
        }
    }

    pub fn with_credential_store(mut self, cred_store: Arc<dyn CredentialStore>) -> Self {
        self.cred_store = Some(cred_store);
        self
    }

    pub fn with_sync_runtime(mut self, runtime: Arc<tokio::runtime::Runtime>) -> Self {
        self.sync_runtime = Some(runtime);
        self
    }

    pub fn with_google_client(mut self, client: GoogleClientConfig) -> Self {
        self.google_client = Some(client);
        self
    }

    pub fn with_notification_sink(mut self, sink: Arc<dyn NotificationSink>) -> Self {
        self.notification_sink = Some(sink);
        self
    }

    pub fn with_badge_sink(mut self, sink: Arc<dyn BadgeSink>) -> Self {
        self.badge_sink = Some(sink);
        self
    }

    pub fn with_scheduled_notification_sink(
        mut self,
        sink: Arc<dyn ScheduledNotificationSink>,
    ) -> Self {
        self.scheduled_notification_sink = Some(sink);
        self
    }

    pub fn with_now_ms(mut self, now_ms: i64) -> Self {
        self.now_ms = Some(now_ms);
        self
    }
}

/// Summary returned by [`run_background_refresh`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackgroundRefreshOutcome {
    pub accounts_synced: usize,
    pub accounts_skipped_locked: usize,
    pub new_mail: usize,
    pub notifications_sent: usize,
    pub badge_count: u32,
    pub snoozes_woke: usize,
    pub reminders_fired: usize,
    pub outbox_sent: usize,
    pub scheduled_notifications: usize,
    pub canceled: bool,
}

async fn wait_cancelled(cancel: &watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    let mut rx = cancel.clone();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

struct BackgroundRefreshContext<'a> {
    user_data_dir: &'a Path,
    store: &'a Store,
    mgr: &'a AccountManager,
    sync_rt: &'a tokio::runtime::Runtime,
    google_client: Option<GoogleClientConfig>,
    notification_sink: &'a dyn NotificationSink,
    badge_sink: &'a dyn BadgeSink,
    scheduled_notification_sink: &'a dyn ScheduledNotificationSink,
    now_ms: i64,
}

fn execute_background_refresh(
    ctx: BackgroundRefreshContext<'_>,
    cancel: &watch::Receiver<bool>,
) -> Result<BackgroundRefreshOutcome, IosBootstrapError> {
    let BackgroundRefreshContext {
        user_data_dir,
        store,
        mgr,
        sync_rt,
        google_client,
        notification_sink,
        badge_sink,
        scheduled_notification_sink,
        now_ms,
    } = ctx;
    let mut outcome = BackgroundRefreshOutcome::default();
    let smtp_router = Arc::new(MapSmtpRouter::new());
    let sign_in_cb: SignInRequiredCallback = {
        let mgr_cb = mgr.clone();
        Arc::new(move |acct_id, _detail| {
            let _ = mgr_cb.mark_needs_sign_in(acct_id);
        })
    };

    let records = mgr.list_records();
    let mut all_arrived: Vec<String> = Vec::new();

    for rec in &records {
        if *cancel.borrow() {
            outcome.canceled = true;
            break;
        }
        let acct = rec.to_account();
        if acct.status != AccountStatus::Connected || acct.kind == AccountKind::Fake {
            continue;
        }
        let imap_cfg = match mgr.imap_config_for_record(
            rec,
            google_client.clone(),
            Some(Arc::clone(&sign_in_cb)),
        ) {
            Ok(cfg) => cfg,
            Err(AccountManagerError::Credential(CredentialStoreError::Denied)) => {
                outcome.accounts_skipped_locked += 1;
                continue;
            }
            Err(_) => continue,
        };
        if let Ok(smtp_cfg) =
            mgr.smtp_config_for_record(rec, google_client.clone(), Some(Arc::clone(&sign_in_cb)))
        {
            smtp_router.insert(rec.id.clone(), Arc::new(MailSendTransport::new(smtp_cfg)));
        }

        let mut eng_cfg = SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
        if !acct.identities.is_empty() {
            eng_cfg.identities = acct.identities.into_iter().map(|i| i.address).collect();
        }
        let engine = SyncEngine::new(
            eng_cfg,
            Box::new(ImapProvider::new(imap_cfg)),
            store.clone(),
            SyncObserver::default(),
        );
        let delta_res = sync_rt.block_on(engine.sync_inbox_delta(cancel));
        sync_rt.block_on(engine.close());
        match delta_res {
            Ok(delta) => {
                if !delta.canceled {
                    outcome.accounts_synced += 1;
                }
                outcome.new_mail += delta.new_mail;
                all_arrived.extend(delta.arrived_threads);
                if delta.canceled {
                    outcome.canceled = true;
                    break;
                }
            }
            Err(_) => {
                // Transient errors or invalid_grant (handled by sign_in_cb) leave other accounts runnable.
                if *cancel.borrow() {
                    outcome.canceled = true;
                    break;
                }
            }
        }
    }

    if !outcome.canceled && !*cancel.borrow() {
        let sched = Scheduler::new(store.clone(), smtp_router, SchedulerConfig::default())
            .with_sent_appender(Arc::new(mgr.clone()));
        outcome.snoozes_woke = sched.run_due_snoozes(now_ms)?;
        outcome.reminders_fired = sched.run_due_reminders(now_ms)?;
        let outbox_res = sync_rt.block_on(async {
            tokio::select! {
                biased;
                _ = wait_cancelled(cancel) => None,
                res = sched.run_due_outbox(now_ms) => Some(res),
            }
        });
        match outbox_res {
            Some(Ok((sent, _))) => outcome.outbox_sent = sent,
            Some(Err(err)) => return Err(err.into()),
            None => outcome.canceled = true,
        }
    }

    let split_accounts: Vec<SplitAccount> = records
        .iter()
        .map(AccountRecord::to_account)
        .map(|a| SplitAccount::from(&a))
        .collect();
    let parsed_splits = load_splits_file(&user_data_dir.join("splits.json"), &split_accounts);
    let rows = store.unified_inbox(normie_app::app::INBOX_LIMIT)?;
    let mut recent = HashMap::new();
    outcome.notifications_sent = notify_arrived_threads(
        store,
        &parsed_splits.splits,
        Some(&rows),
        &all_arrived,
        &mut recent,
        now_ms,
        notification_sink,
    );
    let badge = u32::try_from(unread_badge_count(&rows)).unwrap_or(u32::MAX);
    outcome.badge_count = badge;
    let _ = badge_sink.set_badge(badge);
    let scheduled = reconcile_scheduled_notifications(store, now_ms, scheduled_notification_sink)?;
    outcome.scheduled_notifications = scheduled.len();

    store.flush()?;
    Ok(outcome)
}

/// Runs an Inbox-first, header-only, cancellation-aware one-shot background refresh pass
/// headlessly (even when [`normie_ios_create_view`] has not run yet).
pub fn run_background_refresh(
    config: BackgroundRefreshConfig,
    cancel: &watch::Receiver<bool>,
) -> Result<BackgroundRefreshOutcome, IosBootstrapError> {
    std::fs::create_dir_all(&config.user_data_dir)?;
    let inputs = PathInputs {
        normie_user_data: Some(config.user_data_dir.clone()),
        use_fake: false,
        ..PathInputs::default()
    };
    let db_path = resolve_db_path(&config.user_data_dir, &inputs);
    let store = Store::open(&db_path)?;
    let cred_store = config
        .cred_store
        .unwrap_or_else(default_ios_credential_store);
    let mgr = AccountManager::new(&config.user_data_dir, cred_store, store.clone())?;
    let google_client = config.google_client.or_else(|| {
        INJECTED_GOOGLE_CLIENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    });
    if let Some(ref client) = google_client {
        mgr.set_google_client(Some(client.clone()));
    }
    let sync_rt = match config.sync_runtime {
        Some(rt) => rt,
        None => Arc::new(build_default_sync_runtime()?),
    };
    let notification_sink = config
        .notification_sink
        .unwrap_or_else(|| Arc::new(RuneNotificationSink));
    let badge_sink = config.badge_sink.unwrap_or_else(|| Arc::new(RuneBadgeSink));
    let scheduled_notification_sink = config
        .scheduled_notification_sink
        .unwrap_or_else(|| Arc::new(IosScheduledNotificationSink));
    let now_ms = config.now_ms.unwrap_or_else(normie_core::current_epoch_ms);

    execute_background_refresh(
        BackgroundRefreshContext {
            user_data_dir: &config.user_data_dir,
            store: &store,
            mgr: &mgr,
            sync_rt: &sync_rt,
            google_client,
            notification_sink: notification_sink.as_ref(),
            badge_sink: badge_sink.as_ref(),
            scheduled_notification_sink: scheduled_notification_sink.as_ref(),
            now_ms,
        },
        cancel,
    )
}

fn run_background_refresh_for_ffi(
    cancel: &watch::Receiver<bool>,
) -> Result<BackgroundRefreshOutcome, IosBootstrapError> {
    if is_fake_mode_requested() {
        return Ok(BackgroundRefreshOutcome::default());
    }
    let user_data_dir = resolve_ios_user_data_dir()?;
    if let Some(controller) = active_controller() {
        if controller.use_fake {
            return Ok(BackgroundRefreshOutcome::default());
        }
        if let (Some(mgr), Some(rt)) = (&controller.account_manager, &controller.runtime) {
            let google_client = controller.google_client().or_else(|| {
                INJECTED_GOOGLE_CLIENT
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            });
            let out = execute_background_refresh(
                BackgroundRefreshContext {
                    user_data_dir: &user_data_dir,
                    store: &controller.store,
                    mgr,
                    sync_rt: rt,
                    google_client,
                    notification_sink: &RuneNotificationSink,
                    badge_sink: &RuneBadgeSink,
                    scheduled_notification_sink: &IosScheduledNotificationSink,
                    now_ms: normie_core::current_epoch_ms(),
                },
                cancel,
            )?;
            let updated_records = mgr.list_records();
            controller.app_handle.update(move |app, _| {
                app.account_records = updated_records.clone();
                app.accounts = updated_records
                    .iter()
                    .map(AccountRecord::to_account)
                    .collect();
                let _ = app.refresh_inbox();
                app.refresh_outbox();
                app.pending_status = app.store.pending_status().unwrap_or_default();
            });
            return Ok(out);
        }
    }
    run_background_refresh(BackgroundRefreshConfig::new(user_data_dir), cancel)
}

/// Opaque cancellation token shared between `BGAppRefreshTask.expirationHandler` and
/// [`normie_ios_bg_refresh_run`].
pub struct NormieIosBgCancelToken {
    tx: watch::Sender<bool>,
}

/// Installs `UNUserNotificationCenter.delegate` early (call inside
/// `application(_:didFinishLaunchingWithOptions:)` before returning so cold-launch taps buffer).
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_prepare_notifications() {
    rune_notify::prepare();
}

/// Requests local notification + badge authorization on iOS.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_request_notification_permission() {
    if rune_notify::available() {
        rune_notify::request_permission(|_| {});
    }
}

/// Returns `true` when fake-data mode was configured.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_is_fake_mode() -> bool {
    is_fake_mode_requested()
}

/// Creates a new cancellation token for a single `BGAppRefreshTask` execution.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_bg_refresh_cancel_new() -> *mut NormieIosBgCancelToken {
    let (tx, _rx) = watch::channel(false);
    Box::into_raw(Box::new(NormieIosBgCancelToken { tx }))
}

/// Signals cancellation on `token` (safe to call from `BGAppRefreshTask.expirationHandler`).
///
/// # Safety
/// `token` must be null or a valid pointer returned by [`normie_ios_bg_refresh_cancel_new`] that
/// has not yet been freed.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_bg_refresh_cancel(token: *const NormieIosBgCancelToken) {
    if token.is_null() {
        return;
    }
    // SAFETY: caller guarantees `token` is live for the duration of this call.
    let tok = unsafe { &*token };
    let _ = tok.tx.send(true);
}

/// Frees a cancellation token created by [`normie_ios_bg_refresh_cancel_new`].
///
/// # Safety
/// `token` must be null or a pointer returned by [`normie_ios_bg_refresh_cancel_new`], freed once.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_bg_refresh_cancel_free(token: *mut NormieIosBgCancelToken) {
    if token.is_null() {
        return;
    }
    // SAFETY: caller transfers sole ownership back to Rust once.
    drop(unsafe { Box::from_raw(token) });
}

/// Runs one Inbox-first, header-only, cancellation-aware background refresh pass.
/// Returns `true` when completed without expiration/error, or `false` when canceled or failed.
///
/// # Safety
/// `token` must be null or a valid pointer returned by [`normie_ios_bg_refresh_cancel_new`] that
/// remains alive until this call returns.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_bg_refresh_run(token: *const NormieIosBgCancelToken) -> bool {
    let rx = if token.is_null() {
        watch::channel(false).1
    } else {
        // SAFETY: caller guarantees `token` stays live until this call returns.
        unsafe { &*token }.tx.subscribe()
    };
    matches!(run_background_refresh_for_ffi(&rx), Ok(out) if !out.canceled)
}

/// Simulator selftest helper: routes a notification tap for `thread_key_utf8` (cold or warm).
///
/// # Safety
/// `thread_key_utf8` must be null or a valid NUL-terminated UTF-8 C string for this call.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_selftest_tap_notification(
    thread_key_utf8: *const std::ffi::c_char,
) -> bool {
    if thread_key_utf8.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `thread_key_utf8` is a valid NUL-terminated UTF-8 string.
    let Ok(key) = unsafe { std::ffi::CStr::from_ptr(thread_key_utf8) }.to_str() else {
        return false;
    };
    if key.is_empty() {
        return false;
    }
    route_notification_tap(key);
    true
}

/// Simulator selftest helper: taps a notification for the `index`-th `Thread` in the active list.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_tap_nth_notification(index: usize) -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    let ctrl = Arc::clone(&controller);
    ctrl.app_handle.update(move |app, tx| {
        if let Some(row) = app.rows.get(index).cloned() {
            app.on_notification_clicked(&row.key, Some(tx));
        }
    });
    true
}

/// Registers the Swift `UNUserNotificationCenter` scheduled-notification reconciliation handler.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_register_scheduled_notification_handler(
    handler: Option<ScheduledReconcileFn>,
) {
    *SCHEDULED_RECONCILE_HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
}

/// Simulator selftest helper: seeds `count` future `Snooze` rows into the active `Store`
/// starting at `first_due_ms` (or `now + 120_000` when `<= 0`) spaced by `step_ms` and
/// triggers 64-cap scheduled notification reconciliation through the registered Swift bridge.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_schedule_snoozes(
    count: usize,
    first_due_ms: i64,
    step_ms: i64,
) -> bool {
    use normie_core::domain::{AccountKind, Address, RemoteHeader, SyncState, ThreadAction};
    use normie_core::store::ApplyChangesBatch;

    let Some(controller) = active_controller() else {
        return false;
    };
    let now = normie_core::current_epoch_ms();
    let start_due = if first_due_ms > 0 {
        first_due_ms
    } else {
        now + 120_000
    };
    let step = step_ms.max(1_000);
    let acct = "fake:selftest@example.com";
    let _ = controller
        .store
        .upsert_account(acct, AccountKind::Fake, "selftest@example.com");
    let _ = controller.store.set_mailboxes(
        acct,
        &[normie_core::domain::Mailbox {
            path: "[Gmail]/All Mail".to_string(),
            role: Some(normie_core::domain::MailboxRole::All),
        }],
    );
    let headers: Vec<RemoteHeader> = (0..count)
        .map(|i| RemoteHeader {
            uid: 10_000 + i as u32,
            remote_id: format!("st-{i}"),
            thread_id: Some(format!("st-thr-{i:03}")),
            message_id: Some(format!("<st-{i}@example.com>")),
            in_reply_to: None,
            references: None,
            subject: format!("Scheduled Alert {i:03}"),
            from: Some(Address {
                name: Some(format!("Sender {i:03}")),
                address: format!("s{i}@example.com"),
            }),
            to: vec![Address {
                name: None,
                address: "selftest@example.com".to_string(),
            }],
            date: now - 60_000,
            flags: Vec::new(),
            labels: vec!["\\Inbox".to_string()],
            is_list: Some(false),
        })
        .collect();
    if controller
        .store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 10_000 + count as u32,
                    highest_modseq: Some("1".to_string()),
                }),
                reset: false,
                headers,
                ..ApplyChangesBatch::default()
            },
            now,
        )
        .is_err()
    {
        return false;
    }
    for i in 0..count {
        let key = normie_core::domain::thread_row_key(acct, &format!("st-thr-{i:03}"));
        let due = start_due + (i as i64) * step;
        if controller
            .store
            .record_action(&key, &ThreadAction::Snooze { until: due }, now, 0)
            .is_err()
        {
            return false;
        }
    }
    controller.app_handle.update(|app, _| {
        let _ = app.refresh_inbox();
    });
    true
}

/// Simulator selftest helper: unsnoozes/clears selftest snoozes and reconciles.
#[cfg(any(debug_assertions, test))]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_selftest_clear_snoozes() -> bool {
    let Some(controller) = active_controller() else {
        return false;
    };
    let now = normie_core::current_epoch_ms();
    if let Ok(due) = controller.store.due_snoozes(i64::MAX) {
        for d in due {
            if d.account_id == "fake:selftest@example.com" {
                let _ = controller
                    .store
                    .wake_snooze(&d.account_id, &d.thread_key, now);
            }
        }
    }
    controller.app_handle.update(|app, _| {
        let _ = app.refresh_inbox();
    });
    true
}
