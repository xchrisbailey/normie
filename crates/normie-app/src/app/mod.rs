//! Application state for Normie: [`NormieApp`], its constructors and builders,
//! the Rune hooks, and the key dispatch router. Behaviour is grouped into the
//! domain modules `editors`, `inbox`, `triage`, `composer`, `reader`, `accounts`,
//! and `shell`.

mod accounts;
mod composer;
mod editors;
mod inbox;
mod reader;
mod shell;
mod triage;

use accounts::PendingExternalOAuth;
pub use accounts::{
    AccountTaskEvent, ExternalOAuthStarter, MailCheck, MailCheckOutcome, ServerSearchCallback,
};
pub use composer::has_pending_immediate_outbox_items;
pub use editors::{
    IdentityEditorState, IdentityRowEdit, SnippetEditorState, SplitEditorState, TriRule,
};
pub use inbox::{PULL_INDICATOR_HEIGHT, PULL_REFRESH_THRESHOLD, PullRefreshState};
pub use triage::{
    ReplayRequester, RowSwipeState, SWIPE_DONE_THRESHOLD, SWIPE_LEFT_TRAY_W,
    SWIPE_REVEAL_THRESHOLD, SWIPE_SNOOZE_FULL_THRESHOLD, SyncRequester, UndoEntry,
};

/// Callback invoked when the 5-second Undo Send (`Outbox`) background grace period starts (`true`)
/// or completes/cancels (`false`).
pub type OutboxBgTaskHandler = Arc<dyn Fn(bool) + Send + Sync>;

use crate::attachments::{
    AttachmentError, AttachmentService, MAX_ATTACHMENT_BYTES, RawMessageFetcher,
    load_attachment_payload, safe_filename,
};
#[cfg(target_os = "macos")]
use crate::commands::sync_native_menu;
use crate::commands::{
    active_context as resolve_active_context, color_scheme_of, dispatch_command, token_of_key_event,
};
use crate::reader::{OpenReader, ReaderHost};
use crate::shell::{
    BadgeSink, NoopScheduledNotificationSink, NotificationSink, RuneBadgeSink,
    RuneNotificationSink, ScheduledNotificationSink, notify_arrived_threads,
    reconcile_scheduled_notifications, unread_badge_count,
};
#[cfg(target_os = "macos")]
use crate::shell::{
    LoginItemBackend, RuneLoginItemBackend, TraySink, build_tray_menu, format_tray_title,
    tray_unread_count,
};
use crate::ui::add_account::{AddAccountMode, AddAccountState};
use crate::ui::label_picker::{self, LabelPickerState};
use crate::ui::palette::{self, PaletteState};
use crate::ui::search::{self, SEARCH_LIMIT, SearchState, ServerSearchState};
use crate::ui::settings::{self, SettingsTab};
use crate::ui::theme::ThemePalette;
use crate::ui::toasts::{ToastKind, ToastMessage};
use crate::ui::{
    composer::{self as composer_ui, ComposerState},
    icons, inbox as inbox_ui, key_help, reader as reader_ui, toasts,
    when_picker::{self, WhenPickerMode, WhenPickerState},
};
#[cfg(target_os = "macos")]
use crate::updater::{UpdateState, Updater, UpdaterConfig, update_note};
use normie_core::config::{
    Appearance, ColorMode, Settings, load_settings_or_default, save_settings_atomic,
};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{
    Account, AccountId, AccountKind, AccountStatus, Address, AttachmentPayload, DraftSummary,
    Identity, OutboxItem, OutboxState, PendingStatus, ThreadAction, ThreadRow, generate_message_id,
    parse_addresses, parse_thread_key,
};
use normie_core::keymap::{
    Context, DEFAULT_ACTIONS, KeyResolver, Resolution, ResolvedAction, load_keymap_or_default,
    merge_keymap,
};
use normie_core::reader_cache::{PreparedThread, ReaderPrefetcher};
use normie_core::reply::{Original, ReplyKind, plan_reply};
use normie_core::safe_storage::{
    AccountIdentityRecord, AccountRecord, AccountSecretPayload, ElectronAccountStatus,
    save_account_identities,
};
use normie_core::search::ServerQuery;
use normie_core::snippets::{Snippet, is_valid_trigger, load_snippets_file, save_snippets_atomic};
use normie_core::splits::{
    AccountSummary, SplitAccount, SplitDef, SplitEntry, SplitSummary, StringOrList,
    account_summaries, filter_rows_by_account, is_valid_split_id, load_splits_file,
    parse_splits_value, save_splits_atomic, slugify_split_id, split_summaries,
};
use normie_core::store::{DELETE_HOLD_MS, Store, StoreError};
use normie_core::themes::{
    ActiveTheme, DEFAULT_THEME, ThemeChoice, ThemeList, ThemeStore, ThemeType,
};
#[cfg(target_os = "macos")]
use normie_core::watcher::WatchEvent;
use normie_sync::accounts::{
    AccountManager, AccountSetupError, AccountVerifier, LiveAccountVerifier, account_id_for_gmail,
    account_id_for_password, validate_password_account,
};
use normie_sync::oauth::{
    GoogleClientConfig, LoopbackAuthSession, build_authorization_url, exchange_code,
    fetch_gmail_address, generate_pkce, generate_state, parse_callback_url,
};
use normie_sync::provider::MailProvider;
use normie_sync::sync_engine::{
    AccountSyncStatus, ChangeRollbackNotice, SyncEngineConfig, SyncObserver,
};
#[cfg(target_os = "macos")]
use rune::login_item::LoginItemStatus;
use rune::{
    AppHandle, AppSpec, ColorScheme, Cx, El, Family, Key, KeyEvent, TextEdit, TextStyle, Tx,
    WakeKey, col, el, row, text,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Default `Unified Inbox` query limit.
pub const INBOX_LIMIT: usize = 5000;

/// Number of adjacent `Thread`s prefetched around the active selection.
pub const PREFETCH_RADIUS: usize = 4;

/// Default undo-send hold window in milliseconds (5 seconds).
pub const DEFAULT_UNDO_SEND_MS: i64 = 5_000;

/// Default debounce delay before autosaving Composer edits to SQLite (800 ms).
pub const DEFAULT_DRAFT_SAVE_MS: u64 = 800;

/// Bundled Geist, Geist Mono, Geist Serif, and Katagami (Sans, Round, Text, Serif, Mono) `.ttf` fonts.
pub const BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../../../../assets/fonts/geist-latin-wght-normal.ttf"),
    include_bytes!("../../../../assets/fonts/geist-latin-wght-italic.ttf"),
    include_bytes!("../../../../assets/fonts/geist-mono-latin-wght-normal.ttf"),
    include_bytes!("../../../../assets/fonts/geist-mono-latin-wght-italic.ttf"),
    include_bytes!("../../../../assets/fonts/GeistSerifVF.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiSans.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiSans-Italic.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiRound.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiRound-Italic.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiText.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiText-Italic.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiSerif.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiSerif-Italic.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiMono.ttf"),
    include_bytes!("../../../../assets/fonts/katagami/KatagamiMono-Italic.ttf"),
];

/// Top-level Rune application state for Normie.
pub struct NormieApp {
    pub store: Store,
    pub providers: Vec<Box<dyn MailProvider>>,
    pub server_searcher: Option<ServerSearchCallback>,
    pub prefetcher: ReaderPrefetcher,
    pub accounts: Vec<Account>,
    pub account_records: Vec<AccountRecord>,
    pub account_manager: Option<AccountManager>,
    pub account_verifier: Arc<dyn AccountVerifier>,
    pub google_client_override: Option<GoogleClientConfig>,
    pub external_oauth_starter: Option<ExternalOAuthStarter>,
    pending_external_oauth: Option<PendingExternalOAuth>,
    pub sync_runtime: Option<Arc<tokio::runtime::Runtime>>,
    pub sign_in_errors: BTreeMap<AccountId, String>,
    pub sync_states: BTreeMap<AccountId, AccountSyncStatus>,
    pub network_offline: bool,
    pub pending_status: PendingStatus,
    pub toasts: Vec<ToastMessage>,
    pub next_toast_id: u64,
    pub undo_stack: Vec<UndoEntry>,
    pub replay_requester: Option<ReplayRequester>,
    pub sync_requester: Option<SyncRequester>,
    pub mail_check: MailCheck,
    pub pull_refresh: PullRefreshState,
    pub row_swipe: RowSwipeState,
    pub credential_store: Option<Arc<dyn CredentialStore>>,
    pub add_account: AddAccountState,
    pub removing_account_id: Option<AccountId>,
    pending_account_events: Arc<StdMutex<Vec<AccountTaskEvent>>>,
    in_flight_account_tasks: Arc<std::sync::atomic::AtomicUsize>,
    pub all_rows: Vec<ThreadRow>,
    pub rows: Vec<ThreadRow>,
    pub selected: usize,
    pub version: u64,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
    pub theme_id: String,
    last_system_dark: AtomicBool,
    pub theme_store: ThemeStore,
    pub theme_list: ThemeList,
    pub active_light: ActiveTheme,
    pub active_dark: ActiveTheme,
    pub palette_light: ThemePalette,
    pub palette_dark: ThemePalette,
    pub settings_path: Option<PathBuf>,
    pub accounts_path: Option<PathBuf>,
    pub keymap_path: Option<PathBuf>,
    pub splits_path: Option<PathBuf>,
    pub snippets_path: Option<PathBuf>,
    pub snippets: Vec<Snippet>,
    pub snippet_problems: Vec<String>,
    pub snippet_editor: SnippetEditorState,
    pub splits: Vec<SplitDef>,
    pub split_entries: Vec<SplitEntry>,
    pub split_problems: Vec<String>,
    pub active_split_id: String,
    pub account_filter: Option<AccountId>,
    pub split_more_open: bool,
    pub split_editor: SplitEditorState,
    pub identity_editor: Option<IdentityEditorState>,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub actions: Vec<ResolvedAction>,
    pub resolver: KeyResolver,
    pub keymap_problems: Vec<String>,
    pub palette: PaletteState,
    pub label_picker: LabelPickerState,
    pub search: SearchState,
    pub key_help_open: bool,
    pub last_command: Option<String>,
    pub reader: Option<OpenReader>,
    pub reader_host: ReaderHost,
    pub reader_more_open: bool,
    pub composer: Option<ComposerState>,
    pub when_picker: WhenPickerState,
    pub drafts: Vec<DraftSummary>,
    pub draft_save_ms: u64,
    pub drafts_requester: Option<ReplayRequester>,
    pub outbox_items: Vec<OutboxItem>,
    pub undo_send_ms: i64,
    pub outbox_clock_ms: i64,
    pub outbox_seq: u64,
    pub outbox_notifier: Option<Arc<Notify>>,
    pub outbox_bg_task_handler: Option<OutboxBgTaskHandler>,
    pub attachments: AttachmentService,
    pub app_handle: Option<AppHandle<NormieApp>>,
    #[cfg(target_os = "macos")]
    pub tray_sink: Option<Arc<dyn TraySink>>,
    #[cfg(target_os = "macos")]
    last_tray_snapshot: Option<(usize, bool)>,
    pub notification_sink: Arc<dyn NotificationSink>,
    pub badge_sink: Arc<dyn BadgeSink>,
    pub scheduled_notification_sink: Arc<dyn ScheduledNotificationSink>,
    last_badge_count: Option<u32>,
    recent_notifications: HashMap<String, i64>,
    #[cfg(target_os = "macos")]
    pub login_item_backend: Arc<dyn LoginItemBackend>,
    #[cfg(target_os = "macos")]
    pub login_item_status: LoginItemStatus,
    #[cfg(target_os = "macos")]
    pub login_item_note: Option<String>,
    pub launch_at_login: Option<bool>,
    pub window_hidden: bool,
    #[cfg(target_os = "macos")]
    pub updater: Updater,
    #[cfg(target_os = "macos")]
    pub update_state: UpdateState,
    #[cfg(target_os = "macos")]
    pub update_note: Option<String>,
    #[cfg(target_os = "macos")]
    pub update_history: Vec<UpdateState>,
    pub last_opened_url: Option<String>,
    started_at: Instant,
}

/// Top-level key handler passed to [`AppSpec`].
pub fn on_key(state: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, Some(tx))
}

/// Flushes any dirty Composer draft to SQLite when Rune rests or enters background.
pub fn on_rest(state: &mut NormieApp, _tx: &mut Tx) -> bool {
    let _ = state.flush_composer_draft();
    false
}

fn poll_app(state: &mut NormieApp, _t: f64, tx: &mut Tx) -> bool {
    let pull_changed = state.poll_pull_refresh(tx);
    let outbox_changed = state.poll_outbox_clock(tx);
    let draft_changed = state.poll_draft_autosave(tx);
    let mail_check_changed = state.poll_mail_check(tx);
    let toast_changed = state.poll_toasts();
    let reader_attach_ready = state.reader.is_some()
        && !state.has_modal_overlay()
        && state.reader_host.needs_window_attach_sync();
    pull_changed
        || outbox_changed
        || draft_changed
        || mail_check_changed
        || toast_changed
        || reader_attach_ready
}

/// Top-level view builder passed to [`AppSpec`].
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>) -> El {
    let system_dark = cx.system_dark();
    state.set_last_system_dark(system_dark);
    let palette = state.active_palette(system_dark);
    let titlebar_inset = cx.titlebar_inset();
    if state.settings_open {
        return settings::view(state, cx, palette, system_dark, titlebar_inset);
    }
    let mut root = if inbox_ui::is_two_pane_viewport(cx) {
        let [safe_top, safe_right, safe_bottom, safe_left] = cx.safe_area();
        let usable_w = inbox_ui::usable_viewport_width(cx);
        let inbox_pane_w = (usable_w * 0.40).clamp(300.0, 360.0) + safe_left;
        let left_pane = el()
            .key("two-pane-inbox")
            .w(inbox_pane_w)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], palette.line)
            .child(inbox_ui::view_pane(state, cx, palette, true));
        let right_pane = if let Some(open) = &state.reader {
            el().key("two-pane-reader")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .child(reader_ui::view_pane(
                    state,
                    cx,
                    open,
                    palette,
                    titlebar_inset,
                    true,
                ))
        } else {
            let empty_style =
                TextStyle::new(f32::from(state.appearance.size), 400.0).family(Family::Sans);
            col()
                .key("two-pane-reader-empty")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .pt(safe_top.max(8.0))
                .pb(safe_bottom)
                .pr(safe_right)
                .center()
                .gap(10.0)
                .fill(palette.ground)
                .child(icons::svg_icon(&icons::MAIL_ICON, 40.0, palette.fg3))
                .child(
                    text("Select a Thread to read")
                        .font(empty_style)
                        .color(palette.fg3),
                )
        };
        let mut two_pane = row()
            .key("root")
            .w_full()
            .h_full()
            .fill(palette.ground)
            .child(left_pane)
            .child(right_pane);
        if let Some(toast_el) = toasts::view(state, cx, palette) {
            two_pane = two_pane.child(toast_el);
        }
        two_pane
    } else if let Some(open) = &state.reader {
        reader_ui::view(state, cx, open, palette, titlebar_inset)
    } else {
        let mut inbox_el = inbox_ui::view(state, cx, palette);
        if let Some(toast_el) = toasts::view(state, cx, palette) {
            inbox_el = inbox_el.child(toast_el);
        }
        inbox_el
    };
    if let Some(composer) = &state.composer {
        root = root.child(composer_ui::view(state, cx, composer, palette));
    } else if let Some(toast) = composer_ui::outbox_toast_view(state, cx, palette) {
        root = root.child(toast);
    }
    if state.add_account.open {
        root = root.child(crate::ui::add_account::view(state, cx, palette));
    } else if state.when_picker.open {
        root = root.child(when_picker::view(state, cx, palette));
    } else if state.palette.open {
        root = root.child(palette::view(state, palette));
    } else if state.label_picker.open {
        root = root.child(label_picker::view(state, cx, palette));
    } else if state.search.open {
        root = root.child(search::view(state, cx, palette));
    } else if state.key_help_open {
        root = root.child(key_help::view(state, palette));
    } else if let Some(more_key) = state.row_swipe.more_menu_key.as_deref()
        && let Some(menu) = inbox_ui::swipe_more_menu(state, cx, palette, more_key)
    {
        root = root.child(menu);
    }
    root
}

/// Builds the [`AppSpec`] configured with Normie's bundled Geist & Katagami fonts.
pub fn app_spec(init: fn() -> NormieApp) -> AppSpec<NormieApp> {
    AppSpec {
        min_size: Some((420.0, 360.0)),
        fonts: BUNDLED_FONTS,
        families: ("Geist", "Geist Mono"),
        poll: Some(poll_app),
        on_key: Some(on_key),
        ..AppSpec::new("Normie", (1280.0, 820.0), init, view)
    }
}

impl NormieApp {
    /// Loads the `Unified Inbox` directly from `store`.
    pub fn from_store(
        store: Store,
        appearance: Appearance,
        color_mode: ColorMode,
    ) -> Result<Self, StoreError> {
        Self::from_store_with_providers(store, Vec::new(), appearance, color_mode)
    }

    /// Loads the `Unified Inbox` from `store` alongside configured [`MailProvider`]s.
    pub fn from_store_with_providers(
        store: Store,
        providers: Vec<Box<dyn MailProvider>>,
        appearance: Appearance,
        color_mode: ColorMode,
    ) -> Result<Self, StoreError> {
        Self::with_config(
            store,
            providers,
            appearance,
            color_mode,
            DEFAULT_THEME.to_string(),
            None,
            PathBuf::from("/nonexistent/normie-themes"),
        )
    }

    /// Loads `Unified Inbox`, theme catalog, and persistence paths.
    pub fn with_config(
        store: Store,
        providers: Vec<Box<dyn MailProvider>>,
        appearance: Appearance,
        color_mode: ColorMode,
        theme_id: String,
        settings_path: Option<PathBuf>,
        user_themes_dir: PathBuf,
    ) -> Result<Self, StoreError> {
        let all_rows = store.unified_inbox(INBOX_LIMIT)?;
        let pending_status = store.pending_status().unwrap_or_default();
        let outbox_items = store.list_outbox().unwrap_or_default();
        let drafts = store.list_drafts().unwrap_or_default();
        let prefetcher = ReaderPrefetcher::new(store.clone());
        let appearance = appearance.normalize();
        let theme_store = ThemeStore::new(user_themes_dir);
        let theme_list = theme_store.list();
        let choice = ThemeChoice {
            theme: theme_id.clone(),
            mode: color_mode,
        };
        let active_light = theme_store.active(&choice, false);
        let active_dark = theme_store.active(&choice, true);
        let palette_light = ThemePalette::from_active(&active_light);
        let palette_dark = ThemePalette::from_active(&active_dark);

        let merged = merge_keymap(DEFAULT_ACTIONS, None);
        let resolver = KeyResolver::new(&merged.actions, 1000);
        let parsed_splits = parse_splits_value(None, &[]);
        #[cfg(target_os = "macos")]
        let login_item_backend: Arc<dyn LoginItemBackend> = Arc::new(RuneLoginItemBackend);
        #[cfg(target_os = "macos")]
        let login_item_status = login_item_backend.status();
        let launch_at_login = settings_path
            .as_ref()
            .and_then(|p| {
                p.is_file()
                    .then(|| load_settings_or_default(p).launch_at_login)
            })
            .flatten();
        let mut app = Self {
            store,
            providers,
            server_searcher: None,
            prefetcher,
            accounts: Vec::new(),
            account_records: Vec::new(),
            account_manager: None,
            account_verifier: Arc::new(LiveAccountVerifier::default()),
            google_client_override: None,
            external_oauth_starter: None,
            pending_external_oauth: None,
            sync_runtime: None,
            sign_in_errors: BTreeMap::new(),
            sync_states: BTreeMap::new(),
            network_offline: false,
            pending_status,
            toasts: Vec::new(),
            next_toast_id: 1,
            undo_stack: Vec::new(),
            replay_requester: None,
            sync_requester: None,
            mail_check: MailCheck::Idle,
            pull_refresh: PullRefreshState::default(),
            row_swipe: RowSwipeState::default(),
            credential_store: None,
            add_account: AddAccountState::default(),
            removing_account_id: None,
            pending_account_events: Arc::new(StdMutex::new(Vec::new())),
            in_flight_account_tasks: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            all_rows,
            rows: Vec::new(),
            selected: 0,
            version: 1,
            color_mode,
            appearance,
            theme_id,
            last_system_dark: AtomicBool::new(false),
            theme_store,
            theme_list,
            active_light,
            active_dark,
            palette_light,
            palette_dark,
            settings_path,
            accounts_path: None,
            keymap_path: None,
            splits_path: None,
            snippets_path: None,
            snippets: Vec::new(),
            snippet_problems: Vec::new(),
            snippet_editor: SnippetEditorState::default(),
            splits: parsed_splits.splits,
            split_entries: parsed_splits.entries,
            split_problems: parsed_splits.problems,
            active_split_id: "inbox".to_string(),
            account_filter: None,
            split_more_open: false,
            split_editor: SplitEditorState::default(),
            identity_editor: None,
            settings_open: false,
            settings_tab: SettingsTab::Appearance,
            actions: merged.actions,
            resolver,
            keymap_problems: merged.problems,
            palette: PaletteState::default(),
            label_picker: LabelPickerState::default(),
            search: SearchState::default(),
            key_help_open: false,
            last_command: None,
            reader: None,
            reader_host: ReaderHost::new(),
            reader_more_open: false,
            composer: None,
            when_picker: WhenPickerState::default(),
            drafts,
            draft_save_ms: DEFAULT_DRAFT_SAVE_MS,
            drafts_requester: None,
            outbox_items,
            undo_send_ms: DEFAULT_UNDO_SEND_MS,
            outbox_clock_ms: normie_core::current_epoch_ms(),
            outbox_seq: 1,
            outbox_notifier: None,
            outbox_bg_task_handler: None,
            attachments: AttachmentService::default(),
            app_handle: None,
            #[cfg(target_os = "macos")]
            tray_sink: None,
            #[cfg(target_os = "macos")]
            last_tray_snapshot: None,
            notification_sink: Arc::new(RuneNotificationSink),
            badge_sink: Arc::new(RuneBadgeSink),
            scheduled_notification_sink: Arc::new(NoopScheduledNotificationSink),
            last_badge_count: None,
            recent_notifications: HashMap::new(),
            #[cfg(target_os = "macos")]
            login_item_backend,
            #[cfg(target_os = "macos")]
            login_item_status,
            #[cfg(target_os = "macos")]
            login_item_note: None,
            launch_at_login,
            window_hidden: false,
            #[cfg(target_os = "macos")]
            updater: Updater::new(UpdaterConfig::from_env()),
            #[cfg(target_os = "macos")]
            update_state: UpdateState::Idle,
            #[cfg(target_os = "macos")]
            update_note: None,
            #[cfg(target_os = "macos")]
            update_history: Vec::new(),
            last_opened_url: None,
            started_at: Instant::now(),
        };
        app.recompute_visible_rows();
        app.prefetcher
            .prefetch_adjacent(&app.rows, 0, PREFETCH_RADIUS);
        Ok(app)
    }

    /// Attaches [`Account`] records to [`NormieApp`].
    pub fn with_accounts(mut self, accounts: Vec<Account>) -> Self {
        self.accounts = accounts;
        self.refresh_splits_after_accounts_change();
        self
    }

    /// Attaches raw [`AccountRecord`]s (preserving IMAP/SMTP settings for re-authentication).
    pub fn with_account_records(mut self, records: Vec<AccountRecord>) -> Self {
        self.account_records = records;
        self
    }

    /// Attaches an [`AccountManager`] for live onboarding, OAuth2 PKCE, re-auth, and removal.
    pub fn with_account_manager(mut self, manager: AccountManager) -> Self {
        if self.accounts.is_empty() {
            self.accounts = manager.list_accounts();
        }
        if self.account_records.is_empty() {
            self.account_records = manager.list_records();
        }
        self.account_manager = Some(manager);
        self.refresh_splits_after_accounts_change();
        self
    }

    /// Overrides the [`AccountVerifier`] used for iCloud/IMAP credential checks (for tests).
    pub fn with_account_verifier(mut self, verifier: Arc<dyn AccountVerifier>) -> Self {
        self.account_verifier = verifier;
        self
    }

    /// Overrides the Google Desktop / iOS OAuth client configuration (for tests or iOS bundle injection).
    pub fn with_google_client(mut self, client: GoogleClientConfig) -> Self {
        self.google_client_override = Some(client);
        self
    }

    /// Installs a native external OAuth presenter (e.g. iOS `ASWebAuthenticationSession`)
    /// instead of desktop `LoopbackAuthSession`.
    pub fn with_external_oauth_starter(mut self, starter: ExternalOAuthStarter) -> Self {
        self.external_oauth_starter = Some(starter);
        self
    }

    /// Attaches a shared Tokio runtime for background sync, OAuth2, and credential verification.
    pub fn with_sync_runtime(mut self, runtime: Arc<tokio::runtime::Runtime>) -> Self {
        self.sync_runtime = Some(runtime);
        self
    }

    /// Attaches `accounts.json` path used when persisting Account `Identities`.
    pub fn with_accounts_path(mut self, path: PathBuf) -> Self {
        self.accounts_path = Some(path);
        self
    }

    /// Attaches `splits.json` path and loads configured `Split`s immediately.
    pub fn with_splits_path(mut self, path: PathBuf) -> Self {
        self.reload_splits_from_path(&path);
        self.splits_path = Some(path);
        self
    }

    /// Attaches `snippets.json` path and loads configured [`Snippet`]s immediately.
    pub fn with_snippets_path(mut self, path: PathBuf) -> Self {
        self.reload_snippets_from_path(&path);
        self.snippets_path = Some(path);
        self
    }

    /// Attaches per-`Account` sign-in or migration error messages.
    pub fn with_sign_in_errors(mut self, sign_in_errors: BTreeMap<AccountId, String>) -> Self {
        self.sign_in_errors = sign_in_errors;
        self
    }

    /// Attaches a [`CredentialStore`] used when retrying sign-in.
    pub fn with_credential_store(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.credential_store = Some(store);
        self
    }

    /// Attaches a callback invoked whenever new `pending_changes` or `Undo` edits need server replay.
    pub fn with_replay_requester(mut self, requester: ReplayRequester) -> Self {
        self.replay_requester = Some(requester);
        self
    }

    /// Attaches a callback invoked when the user runs "Check for New Mail".
    pub fn with_sync_requester(mut self, requester: SyncRequester) -> Self {
        self.sync_requester = Some(requester);
        self
    }

    /// Returns current queued/retrying operation counts for the quiet status badge.
    pub fn pending_status(&self) -> PendingStatus {
        self.pending_status
    }

    /// Updates [`PendingStatus`] from background replay/sync and refreshes the status badge.
    pub fn on_pending_status(&mut self, status: PendingStatus) {
        self.pending_status = status;
        self.version = self.version.wrapping_add(1);
    }

    /// Configures the `Outbox` undo-send hold window in milliseconds.
    pub fn with_undo_send_ms(mut self, undo_send_ms: i64) -> Self {
        self.undo_send_ms = undo_send_ms.max(0);
        self
    }

    /// Configures the debounced SQLite draft autosave delay in milliseconds.
    pub fn with_draft_save_ms(mut self, draft_save_ms: u64) -> Self {
        self.draft_save_ms = draft_save_ms;
        self
    }

    /// Attaches a callback invoked whenever local drafts change and server Drafts sync should run.
    pub fn with_drafts_requester(mut self, requester: ReplayRequester) -> Self {
        self.drafts_requester = Some(requester);
        self
    }

    /// Attaches the background `Scheduler` [`Notify`] handle so `Outbox` writes wake it immediately.
    pub fn with_outbox_notifier(mut self, notifier: Arc<Notify>) -> Self {
        self.outbox_notifier = Some(notifier);
        self
    }

    /// Attaches a platform callback invoked when an immediate Undo Send `Outbox` hold window is
    /// active (`true`) or finished/cancelled (`false`).
    pub fn with_outbox_bg_task_handler(mut self, handler: OutboxBgTaskHandler) -> Self {
        self.outbox_bg_task_handler = Some(handler);
        self
    }

    /// Overrides the [`AttachmentService`] used for Open/Save actions in tests or custom hosts.
    pub fn with_attachment_service(mut self, service: AttachmentService) -> Self {
        let existing_fetcher = self.attachments.remote_fetcher().cloned();
        self.attachments = match existing_fetcher {
            Some(fetcher) if service.remote_fetcher().is_none() => {
                service.with_remote_fetcher(fetcher)
            }
            _ => service,
        };
        self
    }

    /// Attaches an on-demand [`RawMessageFetcher`] used when `providers` is empty (live IMAP/Gmail).
    pub fn with_attachment_fetcher(mut self, fetcher: RawMessageFetcher) -> Self {
        self.attachments = self.attachments.with_remote_fetcher(fetcher);
        self
    }

    /// Configures the durable staging directory for Composer attachments and removes stale files.
    pub fn with_attachment_staging_dir(mut self, dir: PathBuf) -> Self {
        self.attachments = self.attachments.with_staging_dir(dir);
        self.cleanup_stale_composer_attachments();
        self
    }

    /// Attaches an async callback for on-demand server search ("Search older mail on server").
    pub fn with_server_searcher(mut self, cb: ServerSearchCallback) -> Self {
        self.server_searcher = Some(cb);
        self
    }

    /// Attaches an [`AppHandle<NormieApp>`] for dynamic native menu, color-scheme, and WebKit updates.
    pub fn with_app_handle(mut self, handle: AppHandle<NormieApp>) -> Self {
        self.set_app_handle(handle);
        self
    }

    /// Attaches `keymap.json` path for live hot-reloading.
    pub fn with_keymap_path(mut self, path: PathBuf) -> Self {
        self.keymap_path = Some(path);
        self
    }

    /// Attaches an [`AppHandle`] for syncing native macOS appearance, menus, WebKit bridge, and prefetch wakeups.
    pub fn set_app_handle(&mut self, handle: AppHandle<NormieApp>) {
        self.reader_host.set_app_handle(handle.clone());
        self.app_handle = Some(handle.clone());
        self.prefetcher.set_on_ready(Arc::new(move |key| {
            let key = key.to_string();
            handle.update(move |app, _| {
                app.on_thread_prefetched(&key);
            });
        }));
        self.sync_native_color_scheme();
    }

    /// Attaches a [`TraySink`] and pushes the current unread badge and menu snapshot.
    #[cfg(target_os = "macos")]
    pub fn with_tray_sink(mut self, sink: Arc<dyn TraySink>) -> Self {
        self.set_tray_sink(sink);
        self
    }

    /// Attaches a [`NotificationSink`] (for headless/unit testing without a signed `.app`).
    pub fn with_notification_sink(mut self, sink: Arc<dyn NotificationSink>) -> Self {
        self.notification_sink = sink;
        self
    }

    /// Attaches a [`BadgeSink`] and pushes the current unread badge count.
    pub fn with_badge_sink(mut self, sink: Arc<dyn BadgeSink>) -> Self {
        self.set_badge_sink(sink);
        self
    }

    /// Attaches a [`ScheduledNotificationSink`] and immediately reconciles future `Snooze`s and `Reminder`s.
    pub fn with_scheduled_notification_sink(
        mut self,
        sink: Arc<dyn ScheduledNotificationSink>,
    ) -> Self {
        self.set_scheduled_notification_sink(sink);
        self
    }

    /// Overrides the [`LoginItemBackend`] and refreshes [`Self::login_item_status`].
    #[cfg(target_os = "macos")]
    pub fn with_login_item_backend(mut self, backend: Arc<dyn LoginItemBackend>) -> Self {
        self.login_item_status = backend.status();
        self.login_item_backend = backend;
        self.login_item_note = None;
        self
    }

    /// Sets the persisted `launch_at_login` preference (`None` defaults to `true`).
    pub fn with_launch_at_login(mut self, launch_at_login: Option<bool>) -> Self {
        self.launch_at_login = launch_at_login;
        self
    }

    /// Overrides the self-updater engine (used in tests and smoke harnesses).
    #[cfg(target_os = "macos")]
    pub fn with_updater(mut self, updater: Updater) -> Self {
        self.update_state = updater.state();
        self.updater = updater;
        self
    }

    /// Whether any modal overlay (`Palette`, `LabelPicker`, `Search`, `KeyHelp`, `Settings`, `AddAccount`, `Composer`, `WhenPicker`, mobile Reader `More` sheet, or mobile swipe `More` menu) currently covers the base view.
    pub fn has_modal_overlay(&self) -> bool {
        self.palette.open
            || self.label_picker.open
            || self.search.open
            || self.key_help_open
            || self.settings_open
            || self.add_account.open
            || self.composer.is_some()
            || self.when_picker.open
            || self.reader_more_open
            || self.row_swipe.more_menu_key.is_some()
    }

    /// Active keyboard/command context (`Reader` when a `Thread` is open, else `List`).
    pub fn active_context(&self) -> Context {
        resolve_active_context(self)
    }

    /// Reloads keybindings from a parsed `keymap.json` value and refreshes native menus.
    pub fn reload_keymap(&mut self, value: Option<&Value>) {
        let merged = merge_keymap(DEFAULT_ACTIONS, value);
        self.actions = merged.actions;
        self.keymap_problems = merged.problems;
        self.resolver.set_actions(&self.actions);
        #[cfg(target_os = "macos")]
        sync_native_menu(self);
    }

    /// Reloads keybindings from `path` (`keymap.json`) on disk and refreshes native menus.
    pub fn reload_keymap_from_path(&mut self, path: &Path) {
        let merged = load_keymap_or_default(path);
        self.actions = merged.actions;
        self.keymap_problems = merged.problems;
        self.resolver.set_actions(&self.actions);
        #[cfg(target_os = "macos")]
        sync_native_menu(self);
    }

    /// Configures the initial `last_system_dark` value (primarily for tests).
    pub fn with_last_system_dark(self, dark: bool) -> Self {
        self.set_last_system_dark(dark);
        self
    }

    pub(super) fn restore_reader_focus_if_needed(&self, tx: Option<&mut Tx>) {
        if let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
    }

    /// Routes keyboard events uniformly through Settings/overlay dismissal and the central command registry.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
        if self.add_account.open {
            if !ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt
                && matches!(ev.key, Key::Escape)
                && !self.add_account.busy
            {
                self.add_account.close();
                return true;
            }
            return false;
        }

        if self.settings_open {
            if ev.mods.cmd
                && !ev.mods.ctrl
                && !ev.mods.alt
                && matches!(&ev.key, Key::Text(t) if t == ",")
            {
                self.close_settings();
                return true;
            }
            if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(ev.key, Key::Escape) {
                if self.identity_editor.is_some() {
                    self.identity_editor = None;
                    return true;
                }
                self.close_settings();
                return true;
            }
            return false;
        }

        if self.when_picker.open {
            if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(ev.key, Key::Escape) {
                self.close_when_picker(tx);
                return true;
            }
            return false;
        }

        if self.reader_more_open {
            if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(ev.key, Key::Escape) {
                self.close_reader_more(tx);
                return true;
            }
            return false;
        }

        if self.row_swipe.more_menu_key.is_some() {
            if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(ev.key, Key::Escape) {
                self.close_swipe_more_menu();
                return true;
            }
            return false;
        }

        if (self.palette.open || self.label_picker.open || self.key_help_open || self.search.open)
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt
            && matches!(ev.key, Key::Escape)
        {
            self.close_overlays(tx);
            return true;
        }

        if self.palette.open || self.label_picker.open || self.key_help_open || self.search.open {
            return false;
        }

        if self.composer.is_some() {
            if palette::is_palette_toggle_key(self, ev) {
                self.toggle_palette(tx);
                return true;
            }
            if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(ev.key, Key::Escape) {
                if let Some(c) = self.composer.as_mut() {
                    if c.snippet_picker_open {
                        c.snippet_picker_open = false;
                        if let Some(tx) = tx {
                            tx.focus("composer-body", false);
                        }
                        return true;
                    }
                    if c.identity_picker_open {
                        c.identity_picker_open = false;
                        return true;
                    }
                    if c.dismiss_active_suggestions() {
                        self.version = self.version.wrapping_add(1);
                        return true;
                    }
                }
                self.close_composer(tx);
                return true;
            }
            if ev.mods.cmd
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.alt
                && matches!(ev.key, Key::Enter)
            {
                return self.open_composer_send_later(tx);
            }
            if composer_ui::is_cmd_shift_h(ev) {
                return self.open_composer_reminder(tx);
            }
            if ev.mods.cmd
                && !ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.alt
                && matches!(ev.key, Key::Enter)
            {
                self.send_composer(tx);
                return true;
            }
            if ev.mods.cmd
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.alt
                && matches!(ev.key, Key::Backspace)
            {
                self.discard_composer(tx);
                return true;
            }
            let is_attach = (ev.mods.cmd || matches!(ev.key, Key::Command(_)))
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.alt
                && (matches!(ev.key, Key::Command(c) if c.eq_ignore_ascii_case(&'a'))
                    || matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("a")));
            if is_attach {
                self.pick_composer_attachments(tx);
                return true;
            }
            return false;
        }

        if !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt
            && matches!(&ev.key, Key::Text(t) if t == ",")
        {
            self.open_settings(SettingsTab::Appearance);
            return true;
        }

        let Some(token) = token_of_key_event(ev) else {
            return false;
        };
        let now_ms = self.started_at.elapsed().as_millis() as u64;
        match self.resolver.feed(&token, self.active_context(), now_ms) {
            Resolution::Action(id) => dispatch_command(self, &id, tx),
            Resolution::Pending => true,
            Resolution::None => false,
        }
    }
}
