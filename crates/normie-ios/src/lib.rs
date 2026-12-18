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
use normie_core::config::{ColorMode, load_settings_or_default};
use normie_core::credentials::CredentialStore;
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::paths::{PathError, PathInputs, resolve_db_path, resolve_user_data_dir_for};
use normie_core::safe_storage::{AccountRecord, accounts_file_path};
use normie_core::store::Store;
use normie_sync::accounts::{AccountManager, AccountManagerError, AccountVerifier};
use normie_sync::oauth::GoogleClientConfig;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use normie_sync::runtime::build_default_sync_runtime;
use normie_sync::scheduler::{
    MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent, SchedulerHandle,
};
use normie_sync::sync_engine::{AccountSyncStatus, SyncEngineConfig};
use rune::{App, AppHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;

const BACKGROUND_STOP_TIMEOUT: Duration = Duration::from_secs(2);

static INJECTED_USER_DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static INJECTED_USE_FAKE: AtomicBool = AtomicBool::new(false);
static INJECTED_GOOGLE_CLIENT: Mutex<Option<GoogleClientConfig>> = Mutex::new(None);
#[cfg(target_os = "ios")]
type OauthPresentFn = unsafe extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_char);
#[cfg(target_os = "ios")]
static OAUTH_PRESENT_HANDLER: Mutex<Option<OauthPresentFn>> = Mutex::new(None);
static ACTIVE_CONTROLLER: Mutex<Option<Arc<IosSyncController>>> = Mutex::new(None);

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
        let _ = rt.block_on(mgr.start_sync_for_record(rec, eng_cfg, observer, None));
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
            .with_app_handle(init_handle)
            .with_keymap_path(keymap_path.clone())
            .with_splits_path(splits_path)
            .with_snippets_path(snippets_path);
            normie.reload_keymap_from_path(&keymap_path);
            normie
        });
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

/// Evaluates Normie's Reader link policy for `url_utf8`:
/// `0 = AllowInitialAboutBlank`, `1 = OpenExternally`, `2 = BlockAndLog`.
///
/// # Safety
/// `url_utf8` must be null or a valid NUL-terminated UTF-8 C string for the duration of this call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_classify_url(
    url_utf8: *const std::ffi::c_char,
    is_initial_about_blank: bool,
) -> i32 {
    if url_utf8.is_null() {
        return 2;
    }
    // SAFETY: caller guarantees `url_utf8` is a valid NUL-terminated C string for this call.
    let Ok(url) = unsafe { std::ffi::CStr::from_ptr(url_utf8) }.to_str() else {
        return 2;
    };
    match classify_navigation_url(url, is_initial_about_blank) {
        LinkDecision::AllowInitialAboutBlank => 0,
        LinkDecision::OpenExternally => 1,
        LinkDecision::BlockAndLog => 2,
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
        ColorMode::Dark
    } else {
        ColorMode::Light
    };
    controller.app_handle.update(move |app, tx| {
        app.choose_theme(&theme_owned, mode, dark, Some(tx));
    });
    true
}

/// Simulator selftest helper: opens or closes the mobile Reader `More` sheet.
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
