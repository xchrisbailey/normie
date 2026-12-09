//! Application state, bundled fonts, theme resolution, Reader lifecycle, and command routing.

use crate::attachments::{
    AttachmentError, AttachmentService, MAX_ATTACHMENT_BYTES, RawMessageFetcher,
    load_attachment_payload, safe_filename,
};
use crate::commands::{
    active_context as resolve_active_context, color_scheme_of, dispatch_command, sync_native_menu,
    token_of_key_event,
};
use crate::reader::{OpenReader, ReaderHost};
use crate::shell::{
    LoginItemBackend, NOTIFY_QUIET_MS, NotificationSink, RuneLoginItemBackend,
    RuneNotificationSink, TraySink, build_notification_payload, build_tray_menu, format_tray_title,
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
    composer::{self, ComposerState},
    inbox, key_help, reader, toasts,
    when_picker::{self, WhenPickerMode, WhenPickerState},
};
use crate::updater::{UpdateState, Updater, UpdaterConfig, update_note};
use normie_core::config::{
    Appearance, ColorMode, Settings, load_settings_or_default, save_settings_atomic,
};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{
    Account, AccountId, AccountKind, AccountStatus, Address, DraftSummary, Identity, OutboxItem,
    OutboxState, PendingStatus, ThreadAction, ThreadRow, generate_message_id, parse_addresses,
    parse_thread_key,
};
use normie_core::keymap::{
    Context, DEFAULT_ACTIONS, KeyResolver, Resolution, ResolvedAction, load_keymap_or_default,
    merge_keymap,
};
use normie_core::reader_cache::ReaderPrefetcher;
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
use normie_core::watcher::WatchEvent;
use normie_sync::accounts::{
    AccountManager, AccountSetupError, AccountVerifier, LiveAccountVerifier, account_id_for_gmail,
    account_id_for_password, validate_password_account,
};
use normie_sync::oauth::{
    GoogleClientConfig, LoopbackAuthSession, exchange_code, fetch_gmail_address, generate_pkce,
    generate_state,
};
use normie_sync::provider::MailProvider;
use normie_sync::sync_engine::{
    AccountSyncStatus, ChangeRollbackNotice, SyncEngineConfig, SyncObserver,
};
use rune::login_item::LoginItemStatus;
use rune::{AppHandle, AppSpec, ColorScheme, Cx, El, Key, KeyEvent, TextEdit, Tx, WakeKey};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

/// Default `Unified Inbox` query limit.
pub const INBOX_LIMIT: usize = 5000;
/// Number of adjacent `Thread`s prefetched around the active selection.
pub const PREFETCH_RADIUS: usize = 4;
/// Default undo-send hold window in milliseconds (5 seconds).
pub const DEFAULT_UNDO_SEND_MS: i64 = 5_000;
/// Default debounce delay before autosaving Composer edits to SQLite (800 ms).
pub const DEFAULT_DRAFT_SAVE_MS: u64 = 800;
/// Coalesced Rune [`WakeKey`] used for debounced Composer draft autosave.
const DRAFT_AUTOSAVE_WAKE: WakeKey = WakeKey::new(169);

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000)
}

/// Bundled Geist, Geist Mono, Geist Serif, and Katagami (Sans, Round, Text, Serif, Mono) `.ttf` fonts.
pub const BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/geist-latin-wght-normal.ttf"),
    include_bytes!("../../../assets/fonts/geist-latin-wght-italic.ttf"),
    include_bytes!("../../../assets/fonts/geist-mono-latin-wght-normal.ttf"),
    include_bytes!("../../../assets/fonts/geist-mono-latin-wght-italic.ttf"),
    include_bytes!("../../../assets/fonts/GeistSerifVF.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiSans.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiSans-Italic.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiRound.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiRound-Italic.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiText.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiText-Italic.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiSerif.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiSerif-Italic.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiMono.ttf"),
    include_bytes!("../../../assets/fonts/katagami/KatagamiMono-Italic.ttf"),
];

/// Tri-state boolean rule filter used by the Settings `Splits` editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriRule {
    #[default]
    Any,
    Only,
    Exclude,
}

impl TriRule {
    pub fn from_option(v: Option<bool>) -> Self {
        match v {
            None => Self::Any,
            Some(true) => Self::Only,
            Some(false) => Self::Exclude,
        }
    }

    pub fn to_option(self) -> Option<bool> {
        match self {
            Self::Any => None,
            Self::Only => Some(true),
            Self::Exclude => Some(false),
        }
    }
}

/// Interactive create/edit form state for the Settings `Splits` tab.
#[derive(Debug, Clone)]
pub struct SplitEditorState {
    pub editing_id: Option<String>,
    pub name: TextEdit,
    pub id: TextEdit,
    pub from: TextEdit,
    pub label: TextEdit,
    pub account: Option<String>,
    pub newsletter: TriRule,
    pub vip: TriRule,
    pub notify: bool,
    pub error: Option<String>,
}

impl Default for SplitEditorState {
    fn default() -> Self {
        Self {
            editing_id: None,
            name: TextEdit::new(""),
            id: TextEdit::new(""),
            from: TextEdit::new(""),
            label: TextEdit::new(""),
            account: None,
            newsletter: TriRule::Any,
            vip: TriRule::Any,
            notify: false,
            error: None,
        }
    }
}

impl SplitEditorState {
    /// Resets the form back to blank "Create Split" mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Populates the form to edit an existing [`SplitEntry`].
    pub fn load_entry(&mut self, entry: &SplitEntry) {
        self.editing_id = Some(entry.id.clone());
        let display_name = entry
            .name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| SplitEntry::default_name_for(&entry.id).to_string());
        self.name = TextEdit::new(&display_name);
        self.id = TextEdit::new(&entry.id);
        self.from = TextEdit::new(
            entry
                .from
                .as_ref()
                .map_or_else(String::new, StringOrList::to_csv),
        );
        self.label = TextEdit::new(
            entry
                .label
                .as_ref()
                .map_or_else(String::new, StringOrList::to_csv),
        );
        self.account = entry.account.clone();
        self.newsletter = TriRule::from_option(entry.newsletter);
        self.vip = TriRule::from_option(entry.vip);
        let default_notify = entry.id == "important";
        self.notify = entry.notify.unwrap_or(default_notify);
        self.error = None;
    }

    /// Converts current form values into a [`SplitEntry`].
    pub fn to_entry(&self) -> Result<SplitEntry, String> {
        let trimmed_name = self.name.text.trim();
        if let Some(ref orig_id) = self.editing_id
            && SplitEntry::is_built_in_id(orig_id)
        {
            let default_name = SplitEntry::default_name_for(orig_id);
            let name_opt = if trimmed_name.is_empty() || trimmed_name == default_name {
                None
            } else {
                Some(trimmed_name.to_string())
            };
            let notify_opt = if orig_id == "accounts" && !self.notify {
                None
            } else {
                Some(self.notify)
            };
            return Ok(SplitEntry {
                id: orig_id.clone(),
                name: name_opt,
                notify: notify_opt,
                from: None,
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            });
        }

        if trimmed_name.is_empty() {
            return Err("Split needs a name.".to_string());
        }
        let raw_id = self.id.text.trim();
        let resolved_id = if let Some(ref orig_id) = self.editing_id {
            if raw_id.is_empty() {
                orig_id.clone()
            } else {
                raw_id.to_ascii_lowercase()
            }
        } else if raw_id.is_empty() {
            slugify_split_id(trimmed_name)
        } else {
            raw_id.to_ascii_lowercase()
        };

        if !is_valid_split_id(&resolved_id) {
            return Err("Split id must use lowercase letters, digits, and '-'.".to_string());
        }
        if SplitEntry::is_built_in_id(&resolved_id) {
            return Err(format!(
                "\"{resolved_id}\" is a reserved built-in Split id."
            ));
        }

        Ok(SplitEntry {
            id: resolved_id,
            name: Some(trimmed_name.to_string()),
            notify: if self.notify { Some(true) } else { None },
            from: StringOrList::from_csv(&self.from.text),
            account: self.account.clone().filter(|s| !s.trim().is_empty()),
            label: StringOrList::from_csv(&self.label.text),
            newsletter: self.newsletter.to_option(),
            vip: self.vip.to_option(),
        })
    }
}

/// Interactive create/edit form state for the Settings `Snippets` section.
#[derive(Debug, Clone)]
pub struct SnippetEditorState {
    pub editing_trigger: Option<String>,
    pub trigger: TextEdit,
    pub name: TextEdit,
    pub text: TextEdit,
    pub error: Option<String>,
}

impl Default for SnippetEditorState {
    fn default() -> Self {
        Self {
            editing_trigger: None,
            trigger: TextEdit::new(""),
            name: TextEdit::new(""),
            text: TextEdit::new(""),
            error: None,
        }
    }
}

impl SnippetEditorState {
    /// Resets the form back to blank "New Snippet" mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Populates the form to edit an existing [`Snippet`].
    pub fn load_snippet(&mut self, snippet: &Snippet) {
        self.editing_trigger = Some(snippet.trigger.clone());
        self.trigger = TextEdit::new(&snippet.trigger);
        self.name = TextEdit::new(&snippet.name);
        self.text = TextEdit::new(&snippet.text);
        self.error = None;
    }

    /// Validates and builds a [`Snippet`] from current form fields.
    pub fn to_snippet(&self) -> Result<Snippet, String> {
        let trigger = self.trigger.text.trim().to_string();
        if trigger.is_empty() {
            return Err("Snippet needs a trigger.".to_string());
        }
        if !is_valid_trigger(&trigger) {
            return Err(
                "Trigger must use letters, digits, '-' and '_' only (starting with a letter or digit)."
                    .to_string(),
            );
        }
        if self.text.text.is_empty() {
            return Err("Snippet needs text.".to_string());
        }
        let raw_name = self.name.text.trim();
        let name = if raw_name.is_empty() {
            trigger.clone()
        } else {
            raw_name.to_string()
        };
        Ok(Snippet {
            trigger,
            name,
            text: self.text.text.clone(),
        })
    }
}

/// One editable `Identity` row inside Settings -> Accounts.
#[derive(Debug, Clone)]
pub struct IdentityRowEdit {
    pub name: TextEdit,
    pub address: TextEdit,
}

/// Form state for managing multiple [`Identity`] entries on one [`Account`].
#[derive(Debug, Clone)]
pub struct IdentityEditorState {
    pub account_id: AccountId,
    pub account_email: String,
    pub rows: Vec<IdentityRowEdit>,
    pub error: Option<String>,
}

impl IdentityEditorState {
    /// Initializes editor rows from `account.identities` (or `account.email` when empty).
    pub fn for_account(account: &Account) -> Self {
        let rows = account
            .effective_identities()
            .into_iter()
            .map(|ident| IdentityRowEdit {
                name: TextEdit::new(ident.name.unwrap_or_default()),
                address: TextEdit::new(ident.address),
            })
            .collect();
        Self {
            account_id: account.id.clone(),
            account_email: account.email.clone(),
            rows,
            error: None,
        }
    }

    /// Appends a new blank `Identity` row inheriting the default row's display name.
    pub fn add_row(&mut self) {
        let default_name = self
            .rows
            .first()
            .map(|r| r.name.text.clone())
            .unwrap_or_default();
        self.rows.push(IdentityRowEdit {
            name: TextEdit::new(default_name),
            address: TextEdit::new(""),
        });
        self.error = None;
    }

    /// Removes row `index` while keeping at least one `Identity` row.
    pub fn remove_row(&mut self, index: usize) {
        if self.rows.len() <= 1 || index >= self.rows.len() {
            return;
        }
        self.rows.remove(index);
        self.error = None;
    }

    /// Moves row `index` to index `0`, marking it as the Account's default `Identity`.
    pub fn make_default(&mut self, index: usize) {
        if index == 0 || index >= self.rows.len() {
            return;
        }
        let chosen = self.rows.remove(index);
        self.rows.insert(0, chosen);
        self.error = None;
    }

    /// Validates all rows and produces normalized [`Identity`] values.
    pub fn to_identities(&self) -> Result<Vec<Identity>, String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for row in &self.rows {
            let addr = row.address.text.trim();
            let name = row.name.text.trim();
            if addr.is_empty() && name.is_empty() {
                continue;
            }
            if addr.is_empty() {
                return Err("Enter an email address for each Identity.".to_string());
            }
            let parsed = parse_addresses(addr);
            if !parsed.invalid.is_empty()
                || parsed.addresses.len() != 1
                || !parsed.addresses[0].address.eq_ignore_ascii_case(addr)
            {
                return Err(format!("Not an email address: {addr}"));
            }
            let normalized_addr = parsed.addresses[0].address.clone();
            if !seen.insert(normalized_addr.to_ascii_lowercase()) {
                return Err(format!("Duplicate Identity address: {normalized_addr}"));
            }
            out.push(Identity {
                account_id: self.account_id.clone(),
                address: normalized_addr,
                name: (!name.is_empty()).then(|| name.to_string()),
            });
        }
        if out.is_empty() {
            return Err("Keep at least one Identity.".to_string());
        }
        Ok(out)
    }
}

/// Completion event posted by background OAuth / Account onboarding / removal tasks.
#[derive(Debug, Clone)]
pub enum AccountTaskEvent {
    UpsertFinished {
        result: Result<AccountRecord, String>,
        error_field: Option<String>,
        reauth_account_id: Option<AccountId>,
    },
    RemoveFinished {
        account_id: AccountId,
        result: Result<(), String>,
    },
}

/// Async server-search hook invoked when the user triggers "Search older mail on server".
pub type ServerSearchCallback = Arc<dyn Fn(ServerQuery, Option<AccountId>, u64) + Send + Sync>;

/// Maximum number of triage actions kept on the in-memory `Undo` (`z`) stack.
const MAX_UNDO_STACK: usize = 50;

/// Entry on the `Undo` (`z`) stack reversing both local SQLite state and server replay.
#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub key: String,
    pub prev: ThreadRow,
    pub change_ids: Vec<i64>,
    pub undo_after: Option<ThreadAction>,
}

/// Callback invoked when local triage or undo operations require background server replay.
pub type ReplayRequester = Arc<dyn Fn(&str) + Send + Sync>;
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
    pub sync_runtime: Option<Arc<tokio::runtime::Runtime>>,
    pub sign_in_errors: BTreeMap<AccountId, String>,
    pub sync_states: BTreeMap<AccountId, AccountSyncStatus>,
    pub pending_status: PendingStatus,
    pub toasts: Vec<ToastMessage>,
    pub next_toast_id: u64,
    pub undo_stack: Vec<UndoEntry>,
    pub replay_requester: Option<ReplayRequester>,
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
    pub attachments: AttachmentService,
    pub app_handle: Option<AppHandle<NormieApp>>,
    pub tray_sink: Option<Arc<dyn TraySink>>,
    last_tray_snapshot: Option<(usize, bool)>,
    pub notification_sink: Arc<dyn NotificationSink>,
    recent_notifications: HashMap<String, i64>,
    pub login_item_backend: Arc<dyn LoginItemBackend>,
    pub login_item_status: LoginItemStatus,
    pub login_item_note: Option<String>,
    pub launch_at_login: Option<bool>,
    pub window_hidden: bool,
    pub updater: Updater,
    pub update_state: UpdateState,
    pub update_note: Option<String>,
    pub update_history: Vec<UpdateState>,
    pub last_opened_url: Option<String>,
    started_at: Instant,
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
        let login_item_backend: Arc<dyn LoginItemBackend> = Arc::new(RuneLoginItemBackend);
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
            sync_runtime: None,
            sign_in_errors: BTreeMap::new(),
            sync_states: BTreeMap::new(),
            pending_status,
            toasts: Vec::new(),
            next_toast_id: 1,
            undo_stack: Vec::new(),
            replay_requester: None,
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
            composer: None,
            when_picker: WhenPickerState::default(),
            drafts,
            draft_save_ms: DEFAULT_DRAFT_SAVE_MS,
            drafts_requester: None,
            outbox_items,
            undo_send_ms: DEFAULT_UNDO_SEND_MS,
            outbox_clock_ms: current_epoch_ms(),
            outbox_seq: 1,
            outbox_notifier: None,
            attachments: AttachmentService::default(),
            app_handle: None,
            tray_sink: None,
            last_tray_snapshot: None,
            notification_sink: Arc::new(RuneNotificationSink),
            recent_notifications: HashMap::new(),
            login_item_backend,
            login_item_status,
            login_item_note: None,
            launch_at_login,
            window_hidden: false,
            updater: Updater::new(UpdaterConfig::from_env()),
            update_state: UpdateState::Idle,
            update_note: None,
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

    /// Overrides the Google Desktop OAuth client configuration (for tests).
    pub fn with_google_client(mut self, client: GoogleClientConfig) -> Self {
        self.google_client_override = Some(client);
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

    /// Returns current queued/retrying operation counts for the quiet status badge.
    pub fn pending_status(&self) -> PendingStatus {
        self.pending_status
    }

    /// Updates [`PendingStatus`] from background replay/sync and refreshes the status badge.
    pub fn on_pending_status(&mut self, status: PendingStatus) {
        self.pending_status = status;
        self.version = self.version.wrapping_add(1);
    }

    /// Handles a permanent server rejection rollback: refreshes `Unified Inbox` from SQLite and
    /// surfaces a visible error toast.
    pub fn on_change_failed(&mut self, notice: &ChangeRollbackNotice) {
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        let msg = if notice.subject.is_empty() {
            "Couldn't apply a change on the server, so it's back as it was".to_string()
        } else {
            format!(
                "Couldn't change \"{}\" on the server, so it's back as it was",
                notice.subject
            )
        };
        self.push_toast(ToastKind::Error, msg);
    }

    /// Pushes a floating toast notification (status note or rollback error).
    pub fn push_toast(&mut self, kind: ToastKind, text: impl Into<String>) -> u64 {
        let text = text.into();
        if kind == ToastKind::Note {
            self.toasts.retain(|t| t.kind != ToastKind::Note);
        }
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        self.toasts.push(ToastMessage { id, kind, text });
        if self.toasts.len() > 6 {
            let drain = self.toasts.len() - 6;
            self.toasts.drain(..drain);
        }
        self.version = self.version.wrapping_add(1);
        id
    }

    /// Dismisses a visible toast notification by `id`.
    pub fn dismiss_toast(&mut self, id: u64) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|t| t.id != id);
        let changed = self.toasts.len() != before;
        if changed {
            self.version = self.version.wrapping_add(1);
        }
        changed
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

    /// Attaches an async callback for on-demand server search ("Search older mail on server").
    pub fn with_server_searcher(mut self, cb: ServerSearchCallback) -> Self {
        self.server_searcher = Some(cb);
        self
    }

    /// Updates sync status for `account_id` and bumps `version` to refresh UI badges.
    pub fn set_sync_status(&mut self, account_id: &str, status: AccountSyncStatus) {
        if let AccountSyncStatus::Error(ref msg) = status
            && msg.contains("Sign-in required:")
        {
            if let Some(acct) = self.accounts.iter_mut().find(|a| a.id == account_id) {
                acct.status = AccountStatus::NeedsSignIn;
            }
            self.sign_in_errors
                .insert(account_id.to_string(), msg.clone());
        }
        self.sync_states.insert(account_id.to_string(), status);
        self.version = self.version.wrapping_add(1);
    }

    /// Returns the aggregate sync status across configured [`Account`]s.
    ///
    /// Priority: `Syncing` if any account is actively syncing, else the first `Error`, else `Idle`.
    pub fn sync_status(&self) -> AccountSyncStatus {
        if self
            .sync_states
            .values()
            .any(|s| matches!(s, AccountSyncStatus::Syncing))
        {
            return AccountSyncStatus::Syncing;
        }
        if let Some(err) = self
            .sync_states
            .values()
            .find(|s| matches!(s, AccountSyncStatus::Error(_)))
        {
            return err.clone();
        }
        AccountSyncStatus::Idle
    }

    /// Re-queries `Unified Inbox` rows from SQLite after background sync persists updates.
    pub fn refresh_inbox(&mut self) -> Result<usize, StoreError> {
        let selected_key = self.selected_row().map(|r| r.key.clone());
        self.all_rows = self.store.unified_inbox(INBOX_LIMIT)?;
        self.recompute_visible_rows();
        if let Some(key) = selected_key
            && let Some(idx) = self.rows.iter().position(|r| r.key == key)
        {
            self.selected = idx;
        }
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        self.version = self.version.wrapping_add(1);
        Ok(self.rows.len())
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
    pub fn with_tray_sink(mut self, sink: Arc<dyn TraySink>) -> Self {
        self.set_tray_sink(sink);
        self
    }

    /// Attaches or replaces the [`TraySink`] and synchronizes the live tray badge and menu.
    pub fn set_tray_sink(&mut self, sink: Arc<dyn TraySink>) {
        self.tray_sink = Some(sink);
        self.last_tray_snapshot = None;
        self.sync_tray();
    }

    /// Returns the unread `Thread` count across the `Unified Inbox` shown on the menu-bar badge.
    pub fn tray_unread_count(&self) -> usize {
        tray_unread_count(&self.all_rows)
    }

    /// Synchronizes the menu-bar tray title and menu items whenever unread count or update readiness changes.
    pub fn sync_tray(&mut self) {
        let Some(ref sink) = self.tray_sink else {
            return;
        };
        let unread = self.tray_unread_count();
        let update_ready = matches!(self.update_state, UpdateState::ReadyToRestart { .. });
        if self.last_tray_snapshot == Some((unread, update_ready)) {
            return;
        }
        self.last_tray_snapshot = Some((unread, update_ready));
        sink.set_title(&format_tray_title(unread));
        sink.set_menu(build_tray_menu(unread, update_ready));
    }

    /// Forces a refresh of the menu-bar tray context menu (for example on `TrayEvent::MenuOpened`).
    pub fn refresh_tray_menu(&self) {
        let Some(ref sink) = self.tray_sink else {
            return;
        };
        let unread = self.tray_unread_count();
        let update_ready = matches!(self.update_state, UpdateState::ReadyToRestart { .. });
        sink.set_menu(build_tray_menu(unread, update_ready));
    }

    /// Handles the main window closing while `App::keep_running` keeps Normie alive in the menu bar.
    pub fn on_window_closed(&mut self) {
        self.window_hidden = true;
        self.reader_host.resign_focus();
        if !rune::quitting()
            && let Some(ref handle) = self.app_handle
        {
            handle.set_dock_icon(false);
        }
    }

    /// Brings Normie's main window back to the foreground and restores the Dock icon.
    pub fn reopen_main_window(&mut self, _tx: Option<&mut Tx>) {
        self.window_hidden = false;
        if let Some(ref handle) = self.app_handle {
            handle.set_dock_icon(true);
            handle.open();
        }
    }

    /// Attaches a [`NotificationSink`] (for headless/unit testing without a signed `.app`).
    pub fn with_notification_sink(mut self, sink: Arc<dyn NotificationSink>) -> Self {
        self.notification_sink = sink;
        self
    }

    /// Overrides the [`LoginItemBackend`] and refreshes [`Self::login_item_status`].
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

    /// Applies default launch-at-login registration on packaged startup (`docs/adr/0002-no-backend.md`).
    ///
    /// When `is_packaged` is `true`, if the user has not disabled launch-at-login and the system
    /// login item is not yet registered (`Disabled`), registers it while ignoring benign errors.
    pub fn sync_launch_at_login_on_startup(&mut self, is_packaged: bool) {
        if !is_packaged {
            return;
        }
        let desired = self.launch_at_login.unwrap_or(true);
        let current = self.login_item_backend.status();
        self.login_item_status = current;
        if desired && current == LoginItemStatus::Disabled {
            if let Ok(status) = self.login_item_backend.set_enabled(true) {
                self.login_item_status = status;
                self.login_item_note = None;
            }
        } else if !desired
            && current == LoginItemStatus::Enabled
            && let Ok(status) = self.login_item_backend.set_enabled(false)
        {
            self.login_item_status = status;
            self.login_item_note = None;
        }
    }

    /// Toggles launch-at-login registration through the configured [`LoginItemBackend`].
    pub fn toggle_launch_at_login(&mut self) -> bool {
        let target = !self.login_item_status.is_enabled();
        self.set_launch_at_login(target)
    }

    /// Sets launch-at-login registration to `enabled` (off the UI thread when `app_handle` is live).
    pub fn set_launch_at_login(&mut self, enabled: bool) -> bool {
        self.login_item_note = None;
        if let Some(handle) = self.app_handle.clone() {
            let backend = Arc::clone(&self.login_item_backend);
            std::thread::spawn(move || {
                let res = backend.set_enabled(enabled);
                handle.update(move |app, _| {
                    app.apply_login_item_result(enabled, res);
                });
            });
            true
        } else {
            let res = self.login_item_backend.set_enabled(enabled);
            self.apply_login_item_result(enabled, res)
        }
    }

    fn apply_login_item_result(
        &mut self,
        requested: bool,
        res: Result<LoginItemStatus, rune::login_item::LoginItemError>,
    ) -> bool {
        match res {
            Ok(status) => {
                self.login_item_status = status;
                self.login_item_note = None;
                self.launch_at_login = Some(requested);
                self.persist_settings();
                self.version = self.version.wrapping_add(1);
                true
            }
            Err(err) => {
                self.login_item_status = self.login_item_backend.status();
                self.login_item_note = Some(err.to_string());
                self.version = self.version.wrapping_add(1);
                false
            }
        }
    }

    /// Opens macOS System Settings -> Login Items when approval is required.
    pub fn open_login_item_settings(&mut self) -> bool {
        if let Some(handle) = self.app_handle.clone() {
            let backend = Arc::clone(&self.login_item_backend);
            std::thread::spawn(move || {
                if let Err(err) = backend.open_settings() {
                    let msg = err.to_string();
                    handle.update(move |app, _| {
                        app.login_item_note = Some(msg);
                        app.version = app.version.wrapping_add(1);
                    });
                }
            });
            true
        } else {
            match self.login_item_backend.open_settings() {
                Ok(()) => true,
                Err(err) => {
                    self.login_item_note = Some(err.to_string());
                    self.version = self.version.wrapping_add(1);
                    false
                }
            }
        }
    }

    /// Evaluates newly arrived `Thread` keys from sync against `Split`s with `notify = true`
    /// and emits native notifications while suppressing duplicates within [`NOTIFY_QUIET_MS`].
    pub fn on_arrived_threads(&mut self, arrived_keys: &[String]) -> usize {
        self.on_arrived_threads_at(arrived_keys, current_epoch_ms())
    }

    /// Clock-injected variant of [`NormieApp::on_arrived_threads`] for deterministic tests.
    pub fn on_arrived_threads_at(&mut self, arrived_keys: &[String], now_ms: i64) -> usize {
        let mut seen = HashSet::new();
        let mut emitted = 0usize;
        for key in arrived_keys {
            if !seen.insert(key.as_str()) {
                continue;
            }
            if let Some(&last_ms) = self.recent_notifications.get(key)
                && now_ms.saturating_sub(last_ms) < NOTIFY_QUIET_MS
            {
                continue;
            }
            let row = self
                .all_rows
                .iter()
                .find(|r| r.key == *key)
                .cloned()
                .or_else(|| {
                    parse_thread_key(key)
                        .and_then(|(acct, tkey)| self.store.thread_row(&acct, &tkey).ok().flatten())
                });
            let Some(row) = row else {
                continue;
            };
            if !self.splits.iter().any(|s| s.notify && s.matches(&row)) {
                continue;
            }
            let payload = build_notification_payload(&row);
            if self.notification_sink.post(&payload) {
                self.recent_notifications.insert(key.clone(), now_ms);
                emitted += 1;
            }
        }
        emitted
    }

    /// Brings Normie to focus / reopens the window and opens the clicked notification's `Thread`.
    pub fn on_notification_clicked(&mut self, thread_key: &str, mut tx: Option<&mut Tx>) -> bool {
        self.reopen_main_window(tx.as_deref_mut());
        self.settings_open = false;
        self.composer = None;
        self.close_overlays(tx.as_deref_mut());

        let row = self
            .all_rows
            .iter()
            .find(|r| r.key == thread_key)
            .cloned()
            .or_else(|| {
                parse_thread_key(thread_key)
                    .and_then(|(acct, tkey)| self.store.thread_row(&acct, &tkey).ok().flatten())
            });
        let Some(row) = row else {
            return false;
        };

        self.active_split_id = "inbox".to_string();
        self.account_filter = None;
        self.recompute_visible_rows();
        self.open_thread_row(row, tx)
    }

    /// Handles a [`rune::TrayEvent`] delivered from the menu-bar icon.
    pub fn handle_tray_event(&mut self, event: rune::TrayEvent, tx: Option<&mut Tx>) {
        match event {
            rune::TrayEvent::Activate { .. } => {
                self.reopen_main_window(tx);
            }
            rune::TrayEvent::MenuOpened => {
                self.refresh_tray_menu();
            }
            rune::TrayEvent::Menu(id) => match id.as_str() {
                "tray.show" => self.reopen_main_window(tx),
                "tray.update.check" => {
                    self.reopen_main_window(None);
                    self.check_for_updates(tx);
                }
                "tray.update.install" => {
                    self.install_or_download_update(tx);
                }
                "tray.quit" => {
                    if let Some(tx_ref) = tx {
                        tx_ref.quit();
                    }
                    if let Some(ref handle) = self.app_handle {
                        handle.quit();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Overrides the self-updater engine (used in tests and smoke harnesses).
    pub fn with_updater(mut self, updater: Updater) -> Self {
        self.update_state = updater.state();
        self.updater = updater;
        self
    }

    /// Applies an [`UpdateState`] transition to UI state and updates the quiet status note.
    pub fn apply_update_state(&mut self, next: UpdateState, explicit: bool) {
        let current_version = self.updater.config().current_version.clone();
        self.update_note = match &next {
            UpdateState::Idle => {
                if explicit {
                    Some(update_note(&next, &current_version))
                } else {
                    None
                }
            }
            _ => Some(update_note(&next, &current_version)),
        };
        self.update_state = next.clone();
        self.update_history.push(next);
        self.sync_tray();
        self.version = self.version.wrapping_add(1);
    }

    /// Triggers an update check (async via `AppHandle` in GUI runs, synchronous in headless/test runs).
    pub fn check_for_updates(&mut self, _tx: Option<&mut Tx>) {
        if matches!(self.update_state, UpdateState::ReadyToRestart { .. }) {
            let current_version = self.updater.config().current_version.clone();
            self.update_note = Some(update_note(&self.update_state, &current_version));
            self.version = self.version.wrapping_add(1);
            return;
        }
        if matches!(
            self.update_state,
            UpdateState::Checking | UpdateState::Downloading { .. }
        ) {
            self.update_note = Some("Checking for updates…".to_string());
            self.version = self.version.wrapping_add(1);
            return;
        }

        if let Some(handle) = self.app_handle.clone() {
            self.apply_update_state(UpdateState::Checking, true);
            self.updater.spawn_check(move |state| {
                handle.update(move |app, _tx| {
                    app.apply_update_state(state, true);
                });
            });
        } else {
            let mut states = Vec::new();
            self.updater.check_now_blocking(|s| states.push(s));
            for state in states {
                self.apply_update_state(state, true);
            }
        }
    }

    /// Installs and relaunches when ready, or opens the browser download URL on `ManualDownload`.
    pub fn install_or_download_update(&mut self, tx: Option<&mut Tx>) -> bool {
        match self.update_state.clone() {
            UpdateState::ReadyToRestart { .. } => match self.updater.install_and_relaunch() {
                Ok(()) => {
                    if let Some(tx) = tx {
                        tx.quit();
                    }
                    if let Some(ref handle) = self.app_handle {
                        handle.quit();
                    }
                    true
                }
                Err(err) => {
                    self.apply_update_state(
                        UpdateState::Error {
                            message: err.to_string(),
                        },
                        true,
                    );
                    false
                }
            },
            UpdateState::ManualDownload { url, .. } => {
                self.last_opened_url = Some(url.clone());
                if let Some(tx) = tx {
                    let _ = tx.open_url(&url);
                } else {
                    let _ = std::process::Command::new("/usr/bin/open")
                        .arg(&url)
                        .spawn();
                }
                true
            }
            _ => {
                self.update_note = Some(
                    "No update is ready to install. Check for Updates looks for one.".to_string(),
                );
                self.version = self.version.wrapping_add(1);
                false
            }
        }
    }

    /// Refreshes the open Reader if a background prefetch completed for its active `Thread`.
    pub fn on_thread_prefetched(&mut self, key: &str) {
        let Some(open) = self.reader.as_mut() else {
            return;
        };
        if open.key == key
            && open.doc.is_none()
            && let Some(doc) = self.prefetcher.get(key)
        {
            open.doc = Some(doc);
            open.render_revision = open.render_revision.wrapping_add(1);
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Whether any modal overlay (`Palette`, `LabelPicker`, `Search`, `KeyHelp`, `Settings`, `AddAccount`, `Composer`, or `WhenPicker`) currently covers the base view.
    pub fn has_modal_overlay(&self) -> bool {
        self.palette.open
            || self.label_picker.open
            || self.search.open
            || self.key_help_open
            || self.settings_open
            || self.add_account.open
            || self.composer.is_some()
            || self.when_picker.open
    }

    /// Iterates over [`Account`]s whose status is [`AccountStatus::NeedsSignIn`].
    pub fn accounts_needing_sign_in(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|a| a.status == AccountStatus::NeedsSignIn)
    }

    /// Retries sign-in for `account_id`.
    ///
    /// Fake [`Account`]s re-authenticate immediately (persisting a fake credential if a
    /// [`CredentialStore`] is attached) and transition back to [`AccountStatus::Connected`].
    /// Gmail triggers Google OAuth2 PKCE loopback sign-in; iCloud/IMAP opens the password
    /// re-authentication modal prefilled with the `Account`'s settings.
    pub fn retry_sign_in(&mut self, account_id: &str, tx: Option<&mut Tx>) -> bool {
        let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() else {
            return false;
        };
        match acct.kind {
            AccountKind::Fake => {
                if let Some(store) = &self.credential_store {
                    let _ = store.write(
                        &account_service_name(&acct.id),
                        &acct.id,
                        br#"{"password":"fake"}"#,
                    );
                }
                if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
                    a.status = AccountStatus::Connected;
                }
                self.sign_in_errors.remove(account_id);
                self.version = self.version.wrapping_add(1);
                true
            }
            AccountKind::Gmail => self.start_gmail_oauth(Some(acct.email), Some(acct.id), tx),
            AccountKind::Imap => {
                self.open_reauth_password(account_id);
                true
            }
        }
    }

    fn ensure_sync_runtime(&mut self) -> Arc<tokio::runtime::Runtime> {
        if let Some(ref rt) = self.sync_runtime {
            return Arc::clone(rt);
        }
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .thread_name("normie-sync")
                .build()
                .expect("failed to build Tokio sync runtime"),
        );
        self.sync_runtime = Some(Arc::clone(&rt));
        rt
    }

    fn refresh_splits_after_accounts_change(&mut self) {
        if let Some(path) = self.splits_path.clone() {
            self.reload_splits_from_path(&path);
        } else {
            let parsed = parse_splits_value(None, &self.split_accounts());
            self.splits = parsed.splits;
            self.split_entries = parsed.entries;
            self.split_problems = parsed.problems;
            self.recompute_visible_rows();
        }
    }

    fn sync_observer_for_app(handle: AppHandle<NormieApp>) -> SyncObserver {
        let status_handle = handle.clone();
        let inbox_handle = handle.clone();
        let arrived_handle = handle.clone();
        let pending_handle = handle.clone();
        let failed_handle = handle;
        SyncObserver {
            on_status: Arc::new(move |account_id, status| {
                let id = account_id.to_string();
                status_handle.update(move |app, _| {
                    app.set_sync_status(&id, status);
                });
            }),
            on_inbox_changed: Arc::new(move |_| {
                inbox_handle.update(|app, _| {
                    let _ = app.refresh_inbox();
                });
            }),
            on_arrived_threads: Arc::new(move |keys| {
                arrived_handle.update(move |app, _| {
                    let _ = app.refresh_inbox();
                    app.on_arrived_threads(&keys);
                });
            }),
            on_pending_changed: Arc::new(move |pending| {
                pending_handle.update(move |app, _| {
                    app.on_pending_status(pending);
                });
            }),
            on_change_failed: Arc::new(move |notice| {
                failed_handle.update(move |app, _| {
                    app.on_change_failed(&notice);
                });
            }),
        }
    }

    fn google_client_config(&self) -> Result<GoogleClientConfig, String> {
        if let Some(ref cfg) = self.google_client_override {
            return Ok(cfg.clone());
        }
        GoogleClientConfig::load_default().map_err(|e| e.to_string())
    }

    /// Opens the Add `Account` modal in Settings for `mode`.
    pub fn open_add_account(&mut self, mode: AddAccountMode) {
        self.removing_account_id = None;
        self.add_account.open_new(mode);
        self.version = self.version.wrapping_add(1);
    }

    /// Opens Settings -> `Accounts` and shows the prefilled password re-auth modal for `account_id`.
    pub fn open_reauth_password(&mut self, account_id: &str) {
        self.reader_host.resign_focus();
        self.settings_tab = SettingsTab::Accounts;
        self.settings_open = true;
        self.removing_account_id = None;
        if let Some(rec) = self
            .account_records
            .iter()
            .find(|r| r.id == account_id)
            .cloned()
            .or_else(|| {
                self.account_manager
                    .as_ref()
                    .and_then(|m| m.record(account_id))
            })
        {
            self.add_account.open_reauth(&rec);
        } else if let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() {
            let rec = AccountRecord {
                id: acct.id,
                kind: acct.kind,
                email: acct.email,
                status: ElectronAccountStatus::NeedsSignIn,
                identities: None,
                settings: None,
            };
            self.add_account.open_reauth(&rec);
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Applies a newly added or re-authenticated [`AccountRecord`] to UI state.
    pub fn apply_account_upsert(&mut self, record: AccountRecord) {
        if let Some(pos) = self.account_records.iter().position(|r| r.id == record.id) {
            self.account_records[pos] = record.clone();
        } else {
            self.account_records.push(record.clone());
        }
        let domain_acct = record.to_account();
        if let Some(pos) = self.accounts.iter().position(|a| a.id == domain_acct.id) {
            self.accounts[pos] = domain_acct;
        } else {
            self.accounts.push(domain_acct);
        }
        self.sign_in_errors.remove(&record.id);
        self.add_account.close();
        self.refresh_splits_after_accounts_change();
        let _ = self.refresh_inbox();
        self.version = self.version.wrapping_add(1);
    }

    /// Updates UI state after an `Account` has been removed from storage.
    pub fn apply_account_removal_local(&mut self, account_id: &str) {
        self.accounts.retain(|a| a.id != account_id);
        self.account_records.retain(|r| r.id != account_id);
        self.sign_in_errors.remove(account_id);
        self.sync_states.remove(account_id);
        if self.removing_account_id.as_deref() == Some(account_id) {
            self.removing_account_id = None;
        }
        if self
            .identity_editor
            .as_ref()
            .is_some_and(|ed| ed.account_id == account_id)
        {
            self.identity_editor = None;
        }
        if self.account_filter.as_deref() == Some(account_id) {
            self.account_filter = None;
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|r| r.account_id == account_id)
        {
            self.close_reader(None);
        }
        let _ = self.refresh_inbox();
        self.refresh_splits_after_accounts_change();
        self.version = self.version.wrapping_add(1);
    }

    /// Handles a completed background [`AccountTaskEvent`].
    pub fn on_account_task_event(&mut self, event: AccountTaskEvent) {
        match event {
            AccountTaskEvent::UpsertFinished {
                result,
                error_field,
                reauth_account_id,
            } => {
                self.add_account.busy = false;
                match result {
                    Ok(record) => {
                        self.apply_account_upsert(record);
                    }
                    Err(msg) => {
                        self.add_account.error = Some(msg.clone());
                        self.add_account.error_field = error_field;
                        if let Some(id) = reauth_account_id {
                            self.sign_in_errors.insert(id, msg);
                        }
                        self.version = self.version.wrapping_add(1);
                    }
                }
            }
            AccountTaskEvent::RemoveFinished { account_id, result } => match result {
                Ok(()) => self.apply_account_removal_local(&account_id),
                Err(msg) => {
                    self.sign_in_errors.insert(account_id, msg);
                    self.removing_account_id = None;
                    self.version = self.version.wrapping_add(1);
                }
            },
        }
    }

    /// Drains any pending headless/background `Account` tasks (for deterministic tests).
    pub fn poll_pending_account_tasks(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let events: Vec<AccountTaskEvent> = {
                let mut guard = self
                    .pending_account_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.drain(..).collect()
            };
            for ev in events {
                self.on_account_task_event(ev);
            }
            if self
                .in_flight_account_tasks
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                let remaining: Vec<AccountTaskEvent> = {
                    let mut guard = self
                        .pending_account_events
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.drain(..).collect()
                };
                for ev in remaining {
                    self.on_account_task_event(ev);
                }
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Validates, verifies, and persists the iCloud or IMAP `Account` in `self.add_account`.
    pub fn submit_add_password_account(&mut self) {
        let input = match self.add_account.to_password_input() {
            Ok(i) => i,
            Err(err) => {
                if let AccountSetupError::Field { ref field, .. } = err {
                    self.add_account.error_field = Some(field.clone());
                } else {
                    self.add_account.error_field = None;
                }
                self.add_account.error = Some(err.to_string());
                self.version = self.version.wrapping_add(1);
                return;
            }
        };

        let settings = match validate_password_account(&input) {
            Ok(s) => s,
            Err(err) => {
                if let AccountSetupError::Field { ref field, .. } = err {
                    self.add_account.error_field = Some(field.clone());
                } else {
                    self.add_account.error_field = None;
                }
                self.add_account.error = Some(err.to_string());
                self.version = self.version.wrapping_add(1);
                return;
            }
        };

        let rt = self.ensure_sync_runtime();
        let verifier = Arc::clone(&self.account_verifier);
        let mgr_opt = self.account_manager.clone();
        let cred_store_opt = self.credential_store.clone();
        let store = self.store.clone();
        let reauth_id = self.add_account.reauth_account_id.clone();

        if let Some(handle) = self.app_handle.clone() {
            self.add_account.busy = true;
            self.add_account.error = None;
            self.add_account.error_field = None;
            self.version = self.version.wrapping_add(1);

            let google_client = self.google_client_config().ok();
            rt.spawn(async move {
                let res = if let Some(mgr) = mgr_opt {
                    match mgr.add_or_reauth_password(input, verifier.as_ref()).await {
                        Ok(rec) => {
                            let acct = rec.to_account();
                            let eng_cfg = SyncEngineConfig::new(
                                acct.id.clone(),
                                acct.kind,
                                acct.email.clone(),
                            );
                            let observer = Self::sync_observer_for_app(handle.clone());
                            let _ = mgr
                                .start_sync_for_record(&rec, eng_cfg, observer, google_client)
                                .await;
                            Ok(rec)
                        }
                        Err(err) => Err((err.to_string(), field_of_setup_err(&err))),
                    }
                } else {
                    Self::verify_and_store_without_manager(
                        input,
                        settings,
                        verifier.as_ref(),
                        cred_store_opt.as_deref(),
                        &store,
                    )
                    .await
                };

                let event = match res {
                    Ok(rec) => AccountTaskEvent::UpsertFinished {
                        result: Ok(rec),
                        error_field: None,
                        reauth_account_id: reauth_id,
                    },
                    Err((msg, field)) => AccountTaskEvent::UpsertFinished {
                        result: Err(msg),
                        error_field: field,
                        reauth_account_id: reauth_id,
                    },
                };
                handle.update(move |app, _| {
                    app.on_account_task_event(event);
                });
            });
        } else {
            // Headless / synchronous test path
            let res = rt.block_on(async {
                if let Some(mgr) = mgr_opt {
                    mgr.add_or_reauth_password(input, verifier.as_ref())
                        .await
                        .map_err(|err| (err.to_string(), field_of_setup_err(&err)))
                } else {
                    Self::verify_and_store_without_manager(
                        input,
                        settings,
                        verifier.as_ref(),
                        cred_store_opt.as_deref(),
                        &store,
                    )
                    .await
                }
            });
            match res {
                Ok(rec) => self.apply_account_upsert(rec),
                Err((msg, field)) => {
                    self.add_account.error = Some(msg);
                    self.add_account.error_field = field;
                    self.version = self.version.wrapping_add(1);
                }
            }
        }
    }

    async fn verify_and_store_without_manager(
        input: normie_sync::accounts::PasswordAccountInput,
        settings: normie_sync::accounts::PasswordAccountSettings,
        verifier: &dyn AccountVerifier,
        cred_store: Option<&dyn CredentialStore>,
        store: &Store,
    ) -> Result<AccountRecord, (String, Option<String>)> {
        verifier
            .verify_password(&settings, &input.password)
            .await
            .map_err(|e| (e.to_string(), field_of_setup_err(&e)))?;
        let id = account_id_for_password(&settings);
        if let Some(cs) = cred_store {
            let payload = serde_json::to_vec(&AccountSecretPayload::Password {
                password: input.password,
            })
            .map_err(|e| (e.to_string(), None))?;
            cs.write(&account_service_name(&id), &id, &payload)
                .map_err(|e| (e.to_string(), None))?;
        }
        store
            .upsert_account(&id, AccountKind::Imap, &settings.email)
            .map_err(|e| (e.to_string(), None))?;
        let settings_val = serde_json::to_value(&settings).map_err(|e| (e.to_string(), None))?;
        Ok(AccountRecord {
            id,
            kind: AccountKind::Imap,
            email: settings.email,
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: Some(settings_val),
        })
    }

    /// Starts Google Desktop OAuth2 PKCE loopback sign-in (new `Account` or re-auth).
    pub fn start_gmail_oauth(
        &mut self,
        login_hint: Option<String>,
        reauth_account_id: Option<AccountId>,
        tx: Option<&mut Tx>,
    ) -> bool {
        let client = match self.google_client_config() {
            Ok(c) => c,
            Err(err) => {
                self.add_account.error = Some(err.clone());
                if let Some(id) = reauth_account_id {
                    self.sign_in_errors.insert(id, err);
                }
                self.version = self.version.wrapping_add(1);
                return false;
            }
        };

        let session = match LoopbackAuthSession::bind() {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                self.add_account.error = Some(msg.clone());
                if let Some(id) = reauth_account_id {
                    self.sign_in_errors.insert(id, msg);
                }
                self.version = self.version.wrapping_add(1);
                return false;
            }
        };

        let pkce = generate_pkce();
        let state = generate_state();
        let redirect_uri = session.redirect_uri();
        let auth_url = match session.authorization_url(
            &client,
            &pkce.challenge,
            &state,
            login_hint.as_deref(),
        ) {
            Ok(u) => u,
            Err(err) => {
                let msg = err.to_string();
                self.add_account.error = Some(msg.clone());
                if let Some(id) = reauth_account_id {
                    self.sign_in_errors.insert(id, msg);
                }
                self.version = self.version.wrapping_add(1);
                return false;
            }
        };

        self.last_opened_url = Some(auth_url.clone());
        if let Some(tx) = tx {
            let _ = tx.open_url(&auth_url);
        } else if self.app_handle.is_some() {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(&auth_url)
                .spawn();
        }

        self.add_account.busy = true;
        self.add_account.error = None;
        self.add_account.error_field = None;
        self.version = self.version.wrapping_add(1);

        let rt = self.ensure_sync_runtime();
        let mgr_opt = self.account_manager.clone();
        let cred_store_opt = self.credential_store.clone();
        let store = self.store.clone();
        let handle_opt = self.app_handle.clone();
        let pending_events = Arc::clone(&self.pending_account_events);
        let in_flight = Arc::clone(&self.in_flight_account_tasks);
        in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        rt.spawn(async move {
            let res: Result<AccountRecord, String> = async {
                let code = session
                    .wait_for_code(&state, Duration::from_secs(300))
                    .await
                    .map_err(|e| e.to_string())?;
                let http = reqwest::Client::new();
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(1_700_000_000_000);
                let tokens =
                    exchange_code(&http, &client, &code, &redirect_uri, &pkce.verifier, now_ms)
                        .await
                        .map_err(|e| e.to_string())?;
                let email = fetch_gmail_address(&http, &client, &tokens.access_token)
                    .await
                    .map_err(|e| e.to_string())?;

                if let Some(mgr) = mgr_opt {
                    let record = mgr
                        .upsert_gmail_tokens(&email, tokens)
                        .map_err(|e| e.to_string())?;
                    if let Some(ref handle) = handle_opt {
                        let acct = record.to_account();
                        let eng_cfg =
                            SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
                        let observer = Self::sync_observer_for_app(handle.clone());
                        let _ = mgr
                            .start_sync_for_record(&record, eng_cfg, observer, Some(client))
                            .await;
                    }
                    Ok(record)
                } else {
                    let id = account_id_for_gmail(&email);
                    if let Some(cs) = cred_store_opt {
                        let payload = serde_json::to_vec(&tokens.to_secret_payload())
                            .map_err(|e| e.to_string())?;
                        cs.write(&account_service_name(&id), &id, &payload)
                            .map_err(|e| e.to_string())?;
                    }
                    store
                        .upsert_account(&id, AccountKind::Gmail, &email)
                        .map_err(|e| e.to_string())?;
                    Ok(AccountRecord {
                        id,
                        kind: AccountKind::Gmail,
                        email,
                        status: ElectronAccountStatus::Ok,
                        identities: None,
                        settings: None,
                    })
                }
            }
            .await;

            let ev = AccountTaskEvent::UpsertFinished {
                result: res,
                error_field: None,
                reauth_account_id,
            };
            if let Some(handle) = handle_opt {
                handle.update(move |app, _| {
                    app.on_account_task_event(ev);
                });
                handle.open();
            } else {
                pending_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(ev);
            }
            in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });

        true
    }

    /// Removes `account_id`: stops its sync task, deletes credentials, clears SQLite & `accounts.json`,
    /// and refreshes `Unified Inbox` + `Splits`.
    pub fn remove_account(&mut self, account_id: &str) {
        let id = account_id.to_string();
        if let Some(mgr) = self.account_manager.clone() {
            let rt = self.ensure_sync_runtime();
            if let Some(handle) = self.app_handle.clone() {
                rt.spawn(async move {
                    let res = mgr.remove_account(&id).await.map_err(|e| e.to_string());
                    handle.update(move |app, _| {
                        app.on_account_task_event(AccountTaskEvent::RemoveFinished {
                            account_id: id,
                            result: res,
                        });
                    });
                });
            } else {
                match rt.block_on(mgr.remove_account(&id)) {
                    Ok(()) => self.apply_account_removal_local(&id),
                    Err(err) => {
                        self.sign_in_errors.insert(id, err.to_string());
                        self.removing_account_id = None;
                        self.version = self.version.wrapping_add(1);
                    }
                }
            }
        } else {
            if let Some(ref cs) = self.credential_store {
                let _ = cs.delete(&account_service_name(&id));
            }
            let _ = self.store.remove_account(&id);
            self.apply_account_removal_local(&id);
        }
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
        sync_native_menu(self);
    }

    /// Reloads keybindings from `path` (`keymap.json`) on disk and refreshes native menus.
    pub fn reload_keymap_from_path(&mut self, path: &Path) {
        let merged = load_keymap_or_default(path);
        self.actions = merged.actions;
        self.keymap_problems = merged.problems;
        self.resolver.set_actions(&self.actions);
        sync_native_menu(self);
    }

    /// Returns whether the last rendered Rune frame reported dark system appearance.
    pub fn last_system_dark(&self) -> bool {
        self.last_system_dark.load(Ordering::Relaxed)
    }

    /// Updates `last_system_dark` (called from `view` and tests).
    pub fn set_last_system_dark(&self, dark: bool) {
        self.last_system_dark.store(dark, Ordering::Relaxed);
    }

    /// Configures the initial `last_system_dark` value (primarily for tests).
    pub fn with_last_system_dark(self, dark: bool) -> Self {
        self.set_last_system_dark(dark);
        self
    }

    /// Returns the resolved [`ActiveTheme`] for the current `system_dark` state.
    pub fn active_theme(&self, system_dark: bool) -> &ActiveTheme {
        if system_dark {
            &self.active_dark
        } else {
            &self.active_light
        }
    }

    /// Returns the resolved [`ThemePalette`] for the current `system_dark` state.
    pub fn active_palette(&self, system_dark: bool) -> &ThemePalette {
        if system_dark {
            &self.palette_dark
        } else {
            &self.palette_light
        }
    }

    /// Re-resolves the theme catalog and cached light/dark palettes from `ThemeStore`.
    pub fn refresh_themes(&mut self) {
        self.theme_list = self.theme_store.list();
        let choice = ThemeChoice {
            theme: self.theme_id.clone(),
            mode: self.color_mode,
        };
        self.active_light = self.theme_store.active(&choice, false);
        self.active_dark = self.theme_store.active(&choice, true);
        self.palette_light = ThemePalette::from_active(&self.active_light);
        self.palette_dark = ThemePalette::from_active(&self.active_dark);
        self.version = self.version.wrapping_add(1);
        self.sync_native_color_scheme();
    }

    fn sync_native_color_scheme(&self) {
        if let Some(ref handle) = self.app_handle {
            let scheme = match self.color_mode {
                ColorMode::System => color_scheme_of(ColorMode::System),
                ColorMode::Light => {
                    if self.active_light.theme.theme_type == ThemeType::Dark {
                        ColorScheme::Dark
                    } else {
                        ColorScheme::Light
                    }
                }
                ColorMode::Dark => {
                    if self.active_dark.theme.theme_type == ThemeType::Light {
                        ColorScheme::Light
                    } else {
                        ColorScheme::Dark
                    }
                }
            };
            handle.set_color_scheme(scheme);
        }
    }

    /// Updates `Theme` and `Color Mode`, refreshes palettes, and persists to `settings.json` atomically.
    pub fn choose_theme(
        &mut self,
        theme_id: &str,
        mode: ColorMode,
        _system_dark: bool,
        _tx: Option<&mut Tx>,
    ) {
        if !self.theme_store.has_theme(theme_id) {
            return;
        }
        self.theme_id = theme_id.to_string();
        self.color_mode = mode;
        self.refresh_themes();
        self.persist_settings();
    }

    /// Updates [`ColorMode`] while keeping the selected `Theme`, persisting atomically.
    pub fn set_color_mode(&mut self, mode: ColorMode) {
        let id = self.theme_id.clone();
        self.choose_theme(&id, mode, false, None);
    }

    /// Updates `Appearance` (typeface, font, size, density, width, reduce motion), syncs Rune font
    /// families, and persists atomically.
    pub fn set_appearance(&mut self, appearance: Appearance, tx: Option<&mut Tx>) {
        let normalized = appearance.normalize();
        let (sans, mono) = normalized.font_families();
        if let Some(tx) = tx {
            tx.set_font_families(sans, mono);
        }
        self.appearance = normalized;
        self.version = self.version.wrapping_add(1);
        self.persist_settings();
    }

    /// Opens the Settings panel on `tab`, resigning `WKWebView` focus cleanly when Reader is open.
    pub fn open_settings(&mut self, tab: SettingsTab) {
        self.reader_host.resign_focus();
        self.settings_tab = tab;
        self.settings_open = true;
    }

    /// Closes the Settings panel.
    pub fn close_settings(&mut self) {
        self.add_account.close();
        self.removing_account_id = None;
        self.settings_open = false;
    }

    /// Toggles the Settings panel open/closed.
    pub fn toggle_settings(&mut self) {
        if !self.settings_open {
            self.reader_host.resign_focus();
        }
        self.settings_open = !self.settings_open;
    }

    /// Opens the `Identities` editor for `account_id` inside Settings -> Accounts.
    pub fn open_identity_editor(&mut self, account_id: &str) {
        if let Some(acct) = self.accounts.iter().find(|a| a.id == account_id) {
            self.identity_editor = Some(IdentityEditorState::for_account(acct));
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Replaces the [`Identity`] list for `account_id` in memory, SQLite, and `accounts.json`.
    pub fn set_account_identities(
        &mut self,
        account_id: &str,
        identities: Vec<Identity>,
    ) -> Result<(), String> {
        let Some(pos) = self.accounts.iter().position(|a| a.id == account_id) else {
            return Err(format!("Account \"{account_id}\" not found."));
        };
        let mut updated = self.accounts[pos].clone();
        updated.identities = identities;

        let mut store_addrs: Vec<String> = updated
            .effective_identities()
            .into_iter()
            .map(|i| i.address)
            .collect();
        if !store_addrs
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&updated.email))
        {
            store_addrs.push(updated.email.clone());
        }
        self.store
            .set_identities(account_id, &store_addrs)
            .map_err(|e| format!("Failed to update SQLite identities: {e}"))?;

        if let Some(ref path) = self.accounts_path {
            save_account_identities(path, &updated)
                .map_err(|e| format!("Failed to save accounts.json: {e}"))?;
        }
        if let Some(rec) = self.account_records.iter_mut().find(|r| r.id == account_id) {
            rec.identities = Some(
                updated
                    .identities
                    .iter()
                    .map(|ident| AccountIdentityRecord {
                        name: ident.name.clone().filter(|n| !n.trim().is_empty()),
                        address: ident.address.clone(),
                    })
                    .collect(),
            );
        }

        self.accounts[pos] = updated;
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Validates and saves the active [`IdentityEditorState`], closing it on success.
    pub fn save_identity_editor(&mut self) -> Result<(), String> {
        let Some(ed) = self.identity_editor.clone() else {
            return Ok(());
        };
        match ed
            .to_identities()
            .and_then(|idents| self.set_account_identities(&ed.account_id, idents))
        {
            Ok(()) => {
                self.identity_editor = None;
                Ok(())
            }
            Err(err) => {
                if let Some(active) = self.identity_editor.as_mut() {
                    active.error = Some(err.clone());
                }
                Err(err)
            }
        }
    }

    /// Applies debounced filesystem reload events from [`normie_core::watcher::ConfigWatcher`].
    /// Returns `true` if UI-visible state changed.
    pub fn apply_watch_events(&mut self, events: &[WatchEvent], tx: Option<&mut Tx>) -> bool {
        let mut changed = false;
        let mut appearance_or_theme_changed = false;
        let mut reload_themes = false;

        for ev in events {
            match ev {
                WatchEvent::SettingsChanged => {
                    if let Some(ref path) = self.settings_path {
                        let next = load_settings_or_default(path);
                        let next_app = next.appearance.normalize();
                        if next.theme != self.theme_id
                            || next.color_mode != self.color_mode
                            || next_app != self.appearance
                        {
                            self.theme_id = next.theme;
                            self.color_mode = next.color_mode;
                            self.appearance = next_app;
                            reload_themes = true;
                            appearance_or_theme_changed = true;
                            changed = true;
                        }
                        if next.launch_at_login != self.launch_at_login {
                            self.launch_at_login = next.launch_at_login;
                            changed = true;
                        }
                    }
                }
                WatchEvent::ThemesChanged => {
                    reload_themes = true;
                    changed = true;
                }
                WatchEvent::KeymapChanged => {
                    if let Some(path) = self.keymap_path.clone() {
                        self.reload_keymap_from_path(&path);
                        changed = true;
                    }
                }
                WatchEvent::SplitsChanged => {
                    if let Some(path) = self.splits_path.clone() {
                        self.reload_splits_from_path(&path);
                        changed = true;
                    }
                }
                WatchEvent::SnippetsChanged => {
                    if let Some(path) = self.snippets_path.clone() {
                        self.reload_snippets_from_path(&path);
                        changed = true;
                    }
                }
            }
        }

        if appearance_or_theme_changed && let Some(tx_ref) = tx {
            let (sans, mono) = self.appearance.font_families();
            tx_ref.set_font_families(sans, mono);
        }
        if reload_themes {
            self.refresh_themes();
        }
        changed
    }

    fn persist_settings(&self) {
        if let Some(ref path) = self.settings_path {
            let settings = Settings {
                theme: self.theme_id.clone(),
                color_mode: self.color_mode,
                appearance: self.appearance.clone(),
                launch_at_login: self.launch_at_login,
            };
            let _ = save_settings_atomic(path, &settings);
        }
    }

    /// Returns the currently selected [`ThreadRow`], if any.
    pub fn selected_row(&self) -> Option<&ThreadRow> {
        self.rows.get(self.selected)
    }

    /// Moves selection to `index` (clamped to valid bounds), prefetches adjacent `Thread`s, and
    /// opens the newly selected `Thread` when the Reader is active.
    pub fn select_index(&mut self, index: usize, mut tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let next = index.min(self.rows.len() - 1);
        if next != self.selected {
            self.selected = next;
            self.prefetcher
                .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
            if let Some(tx_ref) = tx.as_deref_mut()
                && let Some(row) = self.selected_row()
            {
                tx_ref.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", row.account_id, row.thread_key),
                );
            }
            if self.reader.is_some() {
                self.open_selected_thread(tx);
            }
        }
    }

    /// Moves selection by `delta` (`+1` for `j`/`Down`, `-1` for `k`/`Up`) and scrolls into view.
    pub fn move_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let max = self.rows.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max as isize) as usize;
        self.select_index(next, tx);
    }

    /// Selects row `index` and opens its `Thread` in the Reader.
    pub fn open_thread_at(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        if index >= self.rows.len() {
            return false;
        }
        self.selected = index;
        self.open_selected_thread(tx)
    }

    /// Opens the currently selected `Thread` in the Reader (instant on 32-`Thread` LRU cache hit).
    pub fn open_selected_thread(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return false;
        };
        self.open_thread_row(row, tx)
    }

    /// Opens `row` in the Reader (works both for Inbox rows and archived/server Search results).
    pub fn open_thread_row(&mut self, row: ThreadRow, tx: Option<&mut Tx>) -> bool {
        if let Some(pos) = self.rows.iter().position(|r| r.key == row.key) {
            self.selected = pos;
            self.prefetcher
                .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        }

        let doc = if let Some(hit) = self.prefetcher.get(&row.key) {
            Some(hit)
        } else {
            self.prefetcher
                .open_sync(&row.account_id, &row.thread_key, &row.subject)
                .ok()
        };

        self.reader = Some(OpenReader {
            key: row.key,
            account_id: row.account_id,
            thread_key: row.thread_key,
            subject: row.subject,
            doc,
            session_allowed_messages: HashSet::new(),
            last_attachment_event: None,
            status_note: None,
            render_revision: 1,
        });
        self.reader_host.clear_loaded();
        self.version = self.version.wrapping_add(1);

        if let Some(open) = self.reader.as_ref() {
            let palette = self.active_palette(self.last_system_dark());
            self.reader_host
                .sync_document(open, palette, self.has_modal_overlay());
        }
        if let Some(tx) = tx
            && !self.reader_host.native_view.in_window()
        {
            tx.wake_after(Duration::from_millis(16));
        }
        true
    }

    /// Closes the active Reader, returning focus cleanly to Rune's content view.
    pub fn close_reader(&mut self, tx: Option<&mut Tx>) {
        if self.reader.is_none() {
            return;
        }
        self.reader_host.resign_focus();
        self.reader_host.clear_loaded();
        self.reader = None;
        self.version = self.version.wrapping_add(1);
        self.resolver.reset();
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    /// Unlocks remote images for the active `Thread` (`always == false`, `i`) or permanently for
    /// its blocked sender addresses (`always == true`, `Shift+I`), triggering a clean CSP reload.
    pub fn load_reader_images(&mut self, always: bool) -> bool {
        let Some(open) = self.reader.as_mut() else {
            return false;
        };
        if !open.has_blocked_remote_images() {
            return false;
        }
        if always {
            let senders = open.blocked_senders();
            for addr in &senders {
                if let Err(err) = self.store.allow_images_from(addr) {
                    eprintln!("[normie-reader] allow_images_from failed for {addr}: {err}");
                }
                self.prefetcher.invalidate_sender(addr);
            }
            if let Ok(reloaded) =
                self.prefetcher
                    .open_sync(&open.account_id, &open.thread_key, &open.subject)
            {
                open.doc = Some(reloaded);
            } else {
                open.allow_session_images();
            }
            open.render_revision = open.render_revision.wrapping_add(1);
            open.status_note = Some(if senders.is_empty() {
                "Loaded remote images".to_string()
            } else {
                format!("Always loading remote images from {}", senders.join(", "))
            });
            self.version = self.version.wrapping_add(1);
            true
        } else if open.allow_session_images() {
            let key = open.key.clone();
            let ids: Vec<i64> = open.session_allowed_messages.iter().copied().collect();
            self.prefetcher.update_cached(&key, |doc| {
                for m in &mut doc.messages {
                    if ids.contains(&m.id) {
                        let _ = m.sanitized_html(true);
                    }
                }
            });
            self.version = self.version.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Handles an attachment Open/Save click forwarded from Shadow DOM via `WKScriptMessageHandler`.
    pub fn handle_reader_attachment(&mut self, action: &str, message_id: i64, index: usize) {
        let Some(open) = self.reader.as_mut() else {
            return;
        };
        open.last_attachment_event = Some(format!("{action}:{message_id}:{index}"));
        if action != "open" && action != "save" {
            open.status_note = Some(format!("Unsupported attachment action: {action}"));
            self.version = self.version.wrapping_add(1);
            return;
        }

        let content = match self.attachments.resolve_attachment(
            &self.store,
            &mut self.providers,
            message_id,
            index,
        ) {
            Ok(c) => c,
            Err(AttachmentError::NotFound) => {
                open.status_note = Some("That attachment is no longer available.".to_string());
                self.version = self.version.wrapping_add(1);
                return;
            }
            Err(err) => {
                open.status_note = Some(format!("Couldn't load attachment: {err}"));
                self.version = self.version.wrapping_add(1);
                return;
            }
        };

        let display_name = safe_filename(&content.filename);
        let note = match action {
            "open" => match self.attachments.open_attachment(&content) {
                Ok(_) => format!("Opened {display_name}"),
                Err(AttachmentError::RiskyFile(name)) => format!(
                    "\"{name}\" could run code, so Normie won't open it. Save it to look at it."
                ),
                Err(err) => format!("Couldn't open \"{display_name}\": {err}"),
            },
            "save" => match self.attachments.save_attachment(&content) {
                Ok(Some(dest)) => format!("Saved {}", dest.display()),
                Ok(None) => {
                    self.version = self.version.wrapping_add(1);
                    return;
                }
                Err(err) => format!("Couldn't save \"{display_name}\": {err}"),
            },
            _ => return,
        };

        open.status_note = Some(note);
        self.version = self.version.wrapping_add(1);
    }

    /// Returns a mutable reference to the active [`ComposerState`] when mounted.
    pub fn composer_mut(&mut self) -> &mut ComposerState {
        self.composer
            .as_mut()
            .expect("composer_mut called while composer is closed")
    }

    /// Opens the pure Rune `TextEdit` Composer for a new message (`c` / `compose.new`).
    pub fn open_compose_new(&mut self, _tx: Option<&mut Tx>) {
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.key_help_open = false;
        self.composer = Some(ComposerState::new_blank(&self.accounts));
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
    }

    /// Opens the pure Rune `TextEdit` Composer replying to the open or selected `Thread`.
    pub fn open_compose_reply(&mut self, reply_all: bool, tx: Option<&mut Tx>) {
        let kind = if reply_all {
            ReplyKind::ReplyAll
        } else {
            ReplyKind::Reply
        };
        self.open_compose_with_kind(kind, tx);
    }

    /// Opens the pure Rune `TextEdit` Composer forwarding the open or selected `Thread`.
    pub fn open_compose_forward(&mut self, tx: Option<&mut Tx>) {
        self.open_compose_with_kind(ReplyKind::Forward, tx);
    }

    fn open_compose_with_kind(&mut self, kind: ReplyKind, _tx: Option<&mut Tx>) {
        let target = self
            .reader
            .as_ref()
            .map(|r| {
                (
                    r.account_id.clone(),
                    r.thread_key.clone(),
                    r.subject.clone(),
                )
            })
            .or_else(|| {
                self.selected_row().map(|r| {
                    (
                        r.account_id.clone(),
                        r.thread_key.clone(),
                        r.subject.clone(),
                    )
                })
            });
        let draft = if let Some((account_id, thread_key, subject)) = target {
            let acct = self.accounts.iter().find(|a| a.id == account_id);
            let mine: Vec<Address> = acct
                .map(|a| {
                    a.effective_identities()
                        .into_iter()
                        .map(|i| i.to_address())
                        .collect()
                })
                .unwrap_or_default();
            let with_attachments = kind == ReplyKind::Forward;
            let original = self
                .store
                .latest_thread_original(&account_id, &thread_key, with_attachments)
                .ok()
                .flatten()
                .unwrap_or_else(|| Original {
                    subject,
                    ..Original::default()
                });
            let plan = plan_reply(kind, &original, &mine);
            ComposerState::from_reply_plan(kind, acct, plan, &self.accounts)
        } else {
            let mut blank = ComposerState::new_blank(&self.accounts);
            blank.title = match kind {
                ReplyKind::Reply => "Reply",
                ReplyKind::ReplyAll => "Reply All",
                ReplyKind::Forward => "Forward",
            }
            .to_string();
            blank
        };

        self.reader_host.resign_focus();
        self.palette.open = false;
        self.key_help_open = false;
        self.composer = Some(draft);
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
    }

    /// Marks the active Composer draft dirty and arms the debounced SQLite autosave timer.
    pub fn mark_composer_dirty(&mut self, tx: Option<&mut Tx>) {
        let delay = Duration::from_millis(self.draft_save_ms);
        let due_clock = tx.as_ref().map(|t| t.clock() + delay.as_secs_f64());
        if let Some(c) = self.composer.as_mut() {
            c.dirty = true;
            c.autosave_due_clock = due_clock;
        }
        if let Some(tx) = tx {
            tx.wake_after_key(DRAFT_AUTOSAVE_WAKE, delay);
        }
    }

    /// Persists any dirty Composer edits to SQLite immediately and notifies background Drafts sync.
    pub fn flush_composer_draft(&mut self) -> Option<i64> {
        let (draft_id, dirty, content) = {
            let c = self.composer.as_ref()?;
            (c.draft_id, c.dirty, c.to_draft_content())
        };
        if !dirty {
            return draft_id;
        }
        if content.account_id.trim().is_empty() {
            return draft_id;
        }
        let now_ms = current_epoch_ms();
        let Ok(saved_id) = self.store.save_draft(draft_id, &content, now_ms) else {
            return draft_id;
        };
        if let Some(c) = self.composer.as_mut() {
            c.draft_id = Some(saved_id);
            c.dirty = false;
            c.autosave_due_clock = None;
        }
        self.drafts = self.store.list_drafts().unwrap_or_default();
        if let Some(ref req) = self.drafts_requester {
            req(&content.account_id);
        }
        self.version = self.version.wrapping_add(1);
        Some(saved_id)
    }

    /// Checks whether the debounced Composer draft autosave deadline has elapsed.
    pub fn poll_draft_autosave(&mut self, tx: &mut Tx) -> bool {
        let Some(ref composer) = self.composer else {
            return false;
        };
        if !composer.dirty {
            return false;
        }
        let Some(due) = composer.autosave_due_clock else {
            return false;
        };
        if tx.clock() + 1e-9 >= due {
            let _ = self.flush_composer_draft();
            true
        } else {
            false
        }
    }

    /// Reopens a saved draft from SQLite inside the Composer.
    pub fn open_draft(&mut self, draft_id: i64, _tx: Option<&mut Tx>) -> bool {
        let Ok(Some(content)) = self.store.get_draft(draft_id) else {
            self.drafts = self.store.list_drafts().unwrap_or_default();
            self.push_toast(ToastKind::Note, "That draft is gone.");
            return false;
        };
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.key_help_open = false;
        self.composer = Some(ComposerState::from_draft(
            draft_id,
            &content,
            &self.accounts,
        ));
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Attaches one or more local file paths to the active Composer.
    pub fn attach_composer_paths(&mut self, paths: &[PathBuf], tx: Option<&mut Tx>) -> usize {
        if self.composer.is_none() || paths.is_empty() {
            if let Some(c) = self.composer.as_mut() {
                c.drop_hover = false;
            }
            return 0;
        }
        let current_bytes: usize = self
            .composer
            .as_ref()
            .map(|c| {
                c.attachments
                    .iter()
                    .map(|a| a.size_bytes.unwrap_or(0) as usize)
                    .sum()
            })
            .unwrap_or(0);
        let mut total_bytes = current_bytes;
        let mut added = 0usize;
        let mut first_err: Option<String> = None;
        let mut new_payloads = Vec::new();
        for path in paths {
            match load_attachment_payload(path) {
                Ok(payload) => {
                    let size = payload.size_bytes.unwrap_or(0) as usize;
                    if total_bytes + size > MAX_ATTACHMENT_BYTES {
                        first_err.get_or_insert_with(|| {
                            "Attachments exceed the 25 MB limit.".to_string()
                        });
                        break;
                    }
                    total_bytes += size;
                    new_payloads.push(payload);
                    added += 1;
                }
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
        if let Some(c) = self.composer.as_mut() {
            c.drop_hover = false;
            c.attachments.extend(new_payloads);
            c.error = first_err;
        }
        if added > 0 {
            self.mark_composer_dirty(tx);
        }
        self.version = self.version.wrapping_add(1);
        added
    }

    /// Opens the native file chooser (`NSOpenPanel` / test stub) and attaches selected files.
    pub fn pick_composer_attachments(&mut self, tx: Option<&mut Tx>) -> usize {
        if self.composer.is_none() {
            return 0;
        }
        match self.attachments.choose_attachments() {
            Ok(paths) => self.attach_composer_paths(&paths, tx),
            Err(err) => {
                if let Some(c) = self.composer.as_mut() {
                    c.error = Some(err);
                }
                self.version = self.version.wrapping_add(1);
                0
            }
        }
    }

    /// Removes attachment at `index` from the active Composer.
    pub fn remove_composer_attachment(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        let Some(c) = self.composer.as_mut() else {
            return false;
        };
        if index >= c.attachments.len() {
            return false;
        }
        c.attachments.remove(index);
        c.error = None;
        self.mark_composer_dirty(tx);
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Discards the active Composer draft from SQLite (and queues server Drafts deletion) and closes Composer.
    pub fn discard_composer(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(composer) = self.composer.take() else {
            return false;
        };
        if let Some(draft_id) = composer.draft_id
            && let Ok(Some(account_id)) = self.store.delete_draft(draft_id)
            && let Some(ref req) = self.drafts_requester
        {
            req(&account_id);
        }
        self.drafts = self.store.list_drafts().unwrap_or_default();
        self.resolver.reset();
        if composer.draft_id.is_some()
            || !composer.to.chips.is_empty()
            || !composer.to.input.text.trim().is_empty()
            || !composer.subject.text.trim().is_empty()
            || !composer.body.text.trim().is_empty()
            || !composer.attachments.is_empty()
        {
            self.push_toast(ToastKind::Note, "Draft discarded");
        }
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            tx.cancel_wake(DRAFT_AUTOSAVE_WAKE);
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
        true
    }

    /// Closes the Composer overlay cleanly, saving any dirty draft and restoring Reader `WKWebView` focus.
    pub fn close_composer(&mut self, tx: Option<&mut Tx>) {
        if self.composer.is_none() {
            return;
        }
        let _ = self.flush_composer_draft();
        self.composer = None;
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            tx.cancel_wake(DRAFT_AUTOSAVE_WAKE);
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
    }

    /// Validates the active Composer and queues its message in the `Outbox` for the undo-send window.
    pub fn send_composer(&mut self, tx: Option<&mut Tx>) -> bool {
        self.send_composer_at(None, tx)
    }

    /// Validates the active Composer and queues its message in the `Outbox` at `send_at_ms`
    /// (`Send Later`) or after the undo-send hold window (`None`).
    pub fn send_composer_at(&mut self, send_at_ms: Option<i64>, tx: Option<&mut Tx>) -> bool {
        let Some(ref composer) = self.composer else {
            return false;
        };
        let draft_id = composer.draft_id;
        let msg = match composer.to_outgoing() {
            Ok(m) => m,
            Err(err) => {
                if let Some(c) = self.composer.as_mut() {
                    c.error = Some(err);
                }
                self.version = self.version.wrapping_add(1);
                return false;
            }
        };

        let now_ms = current_epoch_ms();
        let seq = self.outbox_seq;
        self.outbox_seq = self.outbox_seq.wrapping_add(1);
        let message_id = generate_message_id(&msg.from.address, now_ms, seq);
        let target_send_at = match send_at_ms {
            Some(at) if at > now_ms => at,
            _ => now_ms + self.undo_send_ms,
        };

        if let Err(err) = self
            .store
            .enqueue_outbox(&msg, &message_id, target_send_at, now_ms)
        {
            if let Some(c) = self.composer.as_mut() {
                c.error = Some(format!("Failed to queue Outbox send: {err}"));
            }
            self.version = self.version.wrapping_add(1);
            return false;
        }

        if let Some(id) = draft_id
            && let Ok(Some(account_id)) = self.store.delete_draft(id)
            && let Some(ref req) = self.drafts_requester
        {
            req(&account_id);
        }
        self.drafts = self.store.list_drafts().unwrap_or_default();

        self.outbox_clock_ms = now_ms;
        let mut sent_recipients = Vec::with_capacity(msg.to.len() + msg.cc.len() + msg.bcc.len());
        sent_recipients.extend(msg.to.iter().cloned());
        sent_recipients.extend(msg.cc.iter().cloned());
        sent_recipients.extend(msg.bcc.iter().cloned());
        let _ = self.store.record_sent_contacts(&sent_recipients, now_ms);
        self.refresh_outbox();
        if let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        self.composer = None;
        self.when_picker.close();
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            tx.cancel_wake(DRAFT_AUTOSAVE_WAKE);
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
            if target_send_at - now_ms <= 60_000 {
                tx.wake_after(Duration::from_millis(250));
            }
        }
        true
    }

    /// Opens the shared `WhenPicker` modal in `Snooze` mode for the active or selected `Thread`.
    pub fn open_snooze_picker(&mut self, _tx: Option<&mut Tx>) -> bool {
        let target_key = self
            .reader
            .as_ref()
            .map(|r| r.key.clone())
            .or_else(|| self.selected_row().map(|r| r.key.clone()));
        let Some(thread_key) = target_key else {
            return false;
        };
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.key_help_open = false;
        self.search.reset(false);
        self.when_picker
            .open_mode(WhenPickerMode::Snooze { thread_key }, current_epoch_ms());
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Opens the shared `WhenPicker` modal in `Send Later` mode for the active Composer.
    pub fn open_composer_send_later(&mut self, _tx: Option<&mut Tx>) -> bool {
        if self.composer.is_none() {
            return false;
        }
        self.when_picker
            .open_mode(WhenPickerMode::SendLater, current_epoch_ms());
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Opens the shared `WhenPicker` modal in `Reminder` mode for the active Composer.
    pub fn open_composer_reminder(&mut self, _tx: Option<&mut Tx>) -> bool {
        if self.composer.is_none() {
            return false;
        }
        self.when_picker
            .open_mode(WhenPickerMode::Reminder, current_epoch_ms());
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Closes `WhenPicker` and restores focus to Composer or Reader as appropriate.
    pub fn close_when_picker(&mut self, mut tx: Option<&mut Tx>) {
        if !self.when_picker.open {
            return;
        }
        let was_snooze = matches!(self.when_picker.mode, WhenPickerMode::Snooze { .. });
        self.when_picker.close();
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        if self.composer.is_some() {
            if let Some(tx_ref) = tx.as_deref_mut() {
                tx_ref.focus("composer-body", false);
            }
        } else if was_snooze {
            self.restore_reader_focus_if_needed(tx);
        }
    }

    /// Confirms the highlighted `WhenPicker` choice.
    pub fn confirm_when_picker(&mut self, tx: Option<&mut Tx>) -> bool {
        let choices = self.when_picker.choices(true);
        if choices.is_empty() {
            return false;
        }
        let idx = self.when_picker.selected.min(choices.len() - 1);
        let at_ms = choices[idx].at_ms;
        self.pick_when_picker(at_ms, tx)
    }

    /// Applies the chosen `at_ms` timestamp for the active `WhenPickerMode`.
    pub fn pick_when_picker(&mut self, at_ms: i64, tx: Option<&mut Tx>) -> bool {
        if !self.when_picker.open {
            return false;
        }
        let mode = self.when_picker.mode.clone();
        self.when_picker.close();
        self.resolver.reset();
        match mode {
            WhenPickerMode::Snooze { thread_key } => self.snooze_thread(&thread_key, at_ms, tx),
            WhenPickerMode::SendLater => self.send_composer_at(Some(at_ms), tx),
            WhenPickerMode::Reminder => {
                if let Some(c) = self.composer.as_mut() {
                    c.remind_at = Some(at_ms);
                    c.remind_shown_at = current_epoch_ms();
                }
                self.version = self.version.wrapping_add(1);
                if let Some(tx_ref) = tx {
                    tx_ref.focus("composer-body", false);
                }
                true
            }
        }
    }

    /// Inserts a snippet matching `trigger` into the active Composer body at the cursor and
    /// focuses the Composer body field.
    pub fn insert_snippet_by_trigger(&mut self, trigger: &str, tx: Option<&mut Tx>) -> bool {
        let Some(snippet_text) = self
            .snippets
            .iter()
            .find(|s| s.trigger.eq_ignore_ascii_case(trigger))
            .map(|s| s.text.clone())
        else {
            return false;
        };
        let Some(composer) = self.composer.as_mut() else {
            return false;
        };
        composer.snippet_picker_open = false;
        composer.snippet_query.clear();
        composer.snippet_selected = 0;
        composer.body.insert(&snippet_text);
        if let Some(tx) = tx {
            tx.focus("composer-body", false);
            self.mark_composer_dirty(Some(tx));
        } else {
            self.mark_composer_dirty(None);
        }
        true
    }
    /// Cancels an `Outbox` item within its hold window (or failed state) and reopens it in Composer.
    pub fn undo_outbox_send(&mut self, item_id: Option<i64>, tx: Option<&mut Tx>) -> bool {
        let target_id = item_id.or_else(|| {
            self.outbox_items
                .iter()
                .rev()
                .find(|item| item.state != OutboxState::Sending)
                .map(|item| item.id)
        });
        let Some(id) = target_id else {
            return false;
        };
        let Ok(Some(msg)) = self.store.cancel_outbox_item(id) else {
            self.refresh_outbox();
            return false;
        };
        self.refresh_outbox();
        if let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.key_help_open = false;
        self.composer = Some(ComposerState::from_outgoing(&msg, &self.accounts));
        self.mark_composer_dirty(tx);
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Re-queries `Outbox` items from SQLite and bumps `version` to refresh the toast.
    pub fn refresh_outbox(&mut self) {
        self.outbox_items = self.store.list_outbox().unwrap_or_default();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        self.outbox_clock_ms = current_epoch_ms();
        self.version = self.version.wrapping_add(1);
    }

    /// Advances the `Outbox` undo-send countdown clock while queued items are waiting.
    pub fn poll_outbox_clock(&mut self, tx: &mut Tx) -> bool {
        if self.outbox_items.is_empty() {
            return false;
        }
        let now_ms = current_epoch_ms();
        let any_countdown = self.outbox_items.iter().any(|i| {
            i.state == OutboxState::Queued && i.send_at > now_ms && i.send_at - now_ms <= 60_000
        });
        if any_countdown {
            tx.wake_after(Duration::from_millis(250));
        }
        let prev_secs = self
            .outbox_items
            .first()
            .filter(|i| i.send_at - self.outbox_clock_ms <= 60_000)
            .map(|i| ((i.send_at - self.outbox_clock_ms + 999) / 1000).max(0));
        let next_secs = self
            .outbox_items
            .first()
            .filter(|i| i.send_at - now_ms <= 60_000)
            .map(|i| ((i.send_at - now_ms + 999) / 1000).max(0));
        self.outbox_clock_ms = now_ms;
        prev_secs != next_secs
    }

    /// Marks the Reply action on the active `Thread`.
    pub fn trigger_reply(&mut self) {
        self.open_compose_reply(false, None);
    }

    fn restore_reader_focus_if_needed(&self, tx: Option<&mut Tx>) {
        if let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
    }

    /// Opens or closes the `Cmd+K` Command Palette overlay, resigning `WKWebView` focus on open.
    pub fn toggle_palette(&mut self, tx: Option<&mut Tx>) {
        self.palette.open = !self.palette.open;
        self.palette.query.clear();
        self.palette.selected = 0;
        if self.palette.open {
            self.drafts = self.store.list_drafts().unwrap_or_default();
            self.reader_host.resign_focus();
            self.label_picker.open = false;
            self.label_picker.query.clear();
            self.label_picker.selected = 0;
            self.key_help_open = false;
            self.search.open = false;
        } else {
            self.restore_reader_focus_if_needed(tx);
        }
        self.resolver.reset();
    }

    /// Opens the fuzzy-searchable `Label` picker modal overlay (`l`) for the selected `Thread`.
    pub fn open_label_picker(&mut self, _tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            return false;
        };
        let label_set = self.store.labels(&row.account_id).unwrap_or_default();
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.search.reset(false);
        self.key_help_open = false;
        self.label_picker = LabelPickerState {
            open: true,
            thread_key: row.key,
            account_id: row.account_id,
            moves: label_set.moves,
            available: label_set.names,
            applied: row.tags.labels,
            query: TextEdit::new(""),
            selected: 0,
        };
        self.resolver.reset();
        true
    }

    /// Opens or closes the `?` keyboard shortcut help overlay, resigning `WKWebView` focus on open.
    pub fn toggle_key_help(&mut self, tx: Option<&mut Tx>) {
        self.key_help_open = !self.key_help_open;
        if self.key_help_open {
            self.reader_host.resign_focus();
            self.palette.open = false;
            self.palette.query.clear();
            self.palette.selected = 0;
            self.label_picker.open = false;
            self.label_picker.query.clear();
            self.label_picker.selected = 0;
            self.search.open = false;
        } else {
            self.restore_reader_focus_if_needed(tx);
        }
        self.resolver.reset();
    }

    /// Dismisses any open modal overlay (`Palette`, `LabelPicker`, `Search`, `KeyHelp`, or `WhenPicker`).
    pub fn close_overlays(&mut self, tx: Option<&mut Tx>) {
        let was_open = self.palette.open
            || self.label_picker.open
            || self.key_help_open
            || self.search.open
            || self.when_picker.open;
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.label_picker.open = false;
        self.label_picker.query.clear();
        self.label_picker.selected = 0;
        self.search.reset(false);
        self.key_help_open = false;
        self.when_picker.close();
        self.resolver.reset();
        if was_open {
            self.restore_reader_focus_if_needed(tx);
        }
    }

    /// Opens the `/` Search modal overlay, resigning `WKWebView` focus if Reader is active.
    pub fn open_search(&mut self, _tx: Option<&mut Tx>) {
        self.reader_host.resign_focus();
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.label_picker.open = false;
        self.label_picker.query.clear();
        self.label_picker.selected = 0;
        self.key_help_open = false;
        self.settings_open = false;
        self.search.reset(true);
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
    }

    /// Closes the `/` Search modal overlay and restores Reader `WKWebView` focus if open.
    pub fn close_search(&mut self, tx: Option<&mut Tx>) {
        if !self.search.open {
            return;
        }
        self.search.reset(false);
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        self.restore_reader_focus_if_needed(tx);
    }

    /// Runs live local SQLite FTS5 search for the current `search.query`.
    pub fn run_local_search(&mut self) {
        self.search.selected = 0;
        self.search.server = ServerSearchState::Idle;
        self.search.generation = self.search.generation.wrapping_add(1);
        self.search.results = self
            .store
            .search(
                &self.search.query.text,
                self.account_filter.as_deref(),
                SEARCH_LIMIT,
            )
            .unwrap_or_default();
        self.version = self.version.wrapping_add(1);
    }

    /// Triggers on-demand server search for older mail matching `search.query`.
    pub fn trigger_server_search(&mut self, _tx: Option<&mut Tx>) -> bool {
        let Some(sq) = normie_core::search::server_query(&self.search.query.text) else {
            return false;
        };
        if matches!(self.search.server, ServerSearchState::Searching) {
            return false;
        }
        self.search.generation = self.search.generation.wrapping_add(1);
        let generation = self.search.generation;
        self.search.server = ServerSearchState::Searching;
        self.version = self.version.wrapping_add(1);

        if let Some(cb) = self.server_searcher.clone() {
            cb(sq, self.account_filter.clone(), generation);
            return true;
        }

        let mut total_fetched = 0usize;
        let mut first_err: Option<String> = None;
        let default_acct = self.accounts.first().map(|a| a.id.clone());
        let acct_filter = self.account_filter.clone();

        for prov in &mut self.providers {
            let acct_id = prov
                .account_id()
                .map(str::to_string)
                .or_else(|| default_acct.clone());
            let Some(acct_id) = acct_id else {
                continue;
            };
            if acct_filter
                .as_deref()
                .is_some_and(|want| want != acct_id.as_str())
            {
                continue;
            }
            match prov.search_server(&acct_id, &self.store, &sq) {
                Ok(n) => total_fetched += n,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                }
            }
        }

        let result = match first_err {
            Some(err) if total_fetched == 0 => Err(err),
            _ => Ok(total_fetched),
        };
        self.finish_server_search(generation, result);
        true
    }

    /// Completes an async server search and merges newly fetched threads into `search.results`.
    pub fn finish_server_search(&mut self, generation: u64, result: Result<usize, String>) {
        if !self.search.open || self.search.generation != generation {
            return;
        }
        let selected_key = self
            .search
            .results
            .get(self.search.selected)
            .map(|r| r.key.clone());
        self.search.server = match result {
            Ok(fetched) => ServerSearchState::Done { fetched },
            Err(err) => ServerSearchState::Error(err),
        };
        self.search.results = self
            .store
            .search(
                &self.search.query.text,
                self.account_filter.as_deref(),
                SEARCH_LIMIT,
            )
            .unwrap_or_default();
        if let Some(key) = selected_key
            && let Some(pos) = self.search.results.iter().position(|r| r.key == key)
        {
            self.search.selected = pos;
        } else {
            self.search.selected = 0;
        }
        let _ = self.refresh_inbox();
        self.version = self.version.wrapping_add(1);
    }

    /// Opens the currently selected search result `Thread` in the Reader.
    pub fn open_selected_search_result(&mut self, tx: Option<&mut Tx>) -> bool {
        self.open_search_result_at(self.search.selected, tx)
    }

    /// Opens search result at `index` in the Reader, dismissing the Search overlay.
    pub fn open_search_result_at(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.search.results.get(index).cloned() else {
            return false;
        };
        self.search.reset(false);
        self.resolver.reset();
        self.open_thread_row(row, tx)
    }

    /// Returns configured [`SplitAccount`] descriptors for rule resolution.
    pub fn split_accounts(&self) -> Vec<SplitAccount> {
        self.accounts.iter().map(SplitAccount::from).collect()
    }

    /// Returns `all_rows` filtered by the currently selected `Account` filter (`None` = all).
    pub fn account_filtered_rows(&self) -> Vec<ThreadRow> {
        filter_rows_by_account(&self.all_rows, self.account_filter.as_deref())
    }

    /// Computes total and unread counts for each `Split` over the active `Account` filter.
    pub fn split_summaries(&self) -> BTreeMap<String, SplitSummary> {
        let filtered = self.account_filtered_rows();
        split_summaries(&self.splits, &filtered, 0)
    }

    /// Computes total and unread counts per `Account` across `all_rows`.
    pub fn account_summaries(&self) -> Vec<AccountSummary> {
        account_summaries(&self.accounts, &self.all_rows)
    }

    /// Returns the currently active [`SplitDef`] (falling back to the first `Split`).
    pub fn active_split(&self) -> &SplitDef {
        self.splits
            .iter()
            .find(|s| s.id == self.active_split_id)
            .unwrap_or(&self.splits[0])
    }

    fn recompute_visible_rows(&mut self) {
        if !self.splits.iter().any(|s| s.id == self.active_split_id) {
            self.active_split_id = self
                .splits
                .first()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "inbox".to_string());
        }
        let split = self.active_split().clone();
        let acct_filter = self.account_filter.as_deref();
        self.rows = self
            .all_rows
            .iter()
            .filter(|r| acct_filter.is_none_or(|id| r.account_id == id) && split.matches(r))
            .cloned()
            .collect();
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
        self.sync_tray();
    }

    /// Opens `Split` `id`, resetting selection to the top of the list.
    pub fn open_split(&mut self, id: &str, mut tx: Option<&mut Tx>) -> bool {
        if !self.splits.iter().any(|s| s.id == id) {
            return false;
        }
        self.close_reader(tx.as_deref_mut());
        self.active_split_id = id.to_string();
        self.split_more_open = false;
        self.selected = 0;
        self.recompute_visible_rows();
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx
            && let Some(row) = self.selected_row()
        {
            tx.scroll_into_view_in(
                "inbox-scroll",
                format!("row-{}-{}", row.account_id, row.thread_key),
            );
        }
        true
    }

    /// Cycles to the next (`delta > 0`) or previous (`delta < 0`) `Split` tab.
    pub fn step_split(&mut self, delta: isize, tx: Option<&mut Tx>) -> bool {
        if self.splits.is_empty() {
            return false;
        }
        let cur = self
            .splits
            .iter()
            .position(|s| s.id == self.active_split_id)
            .unwrap_or(0) as isize;
        let len = self.splits.len() as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let next_id = self.splits[next].id.clone();
        self.open_split(&next_id, tx)
    }

    /// Narrows the `Unified Inbox` (and active `Split`) to `account_id`, or `None` for all `Account`s.
    pub fn set_account_filter(
        &mut self,
        account_id: Option<String>,
        mut tx: Option<&mut Tx>,
    ) -> bool {
        if let Some(ref id) = account_id
            && !self.accounts.iter().any(|a| &a.id == id)
        {
            return false;
        }
        self.close_reader(tx.as_deref_mut());
        self.account_filter = account_id;
        self.selected = 0;
        self.recompute_visible_rows();
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx
            && let Some(row) = self.selected_row()
        {
            tx.scroll_into_view_in(
                "inbox-scroll",
                format!("row-{}-{}", row.account_id, row.thread_key),
            );
        }
        true
    }

    /// Applies `0` (`All Accounts`) or `1..=9` (`Account` index `n - 1`) filter command.
    pub fn filter_account_number(&mut self, n: usize, tx: Option<&mut Tx>) -> bool {
        if n == 0 {
            return self.set_account_filter(None, tx);
        }
        let Some(acct_id) = self.accounts.get(n - 1).map(|a| a.id.clone()) else {
            return false;
        };
        self.set_account_filter(Some(acct_id), tx)
    }

    /// Reloads `splits.json` from `path`, updating `splits`, `split_entries`, and visible rows.
    pub fn reload_splits_from_path(&mut self, path: &Path) {
        let parsed = load_splits_file(path, &self.split_accounts());
        self.splits = parsed.splits;
        self.split_entries = parsed.entries;
        self.split_problems = parsed.problems;
        self.recompute_visible_rows();
        self.version = self.version.wrapping_add(1);
    }

    fn apply_and_persist_split_entries(
        &mut self,
        next_entries: Vec<SplitEntry>,
    ) -> Result<(), String> {
        let val = serde_json::to_value(&next_entries).map_err(|e| e.to_string())?;
        let parsed = parse_splits_value(Some(&val), &self.split_accounts());
        if !parsed.problems.is_empty() {
            return Err(parsed.problems.join("; "));
        }
        if let Some(ref path) = self.splits_path {
            save_splits_atomic(path, &parsed.entries).map_err(|e| e.to_string())?;
        }
        self.splits = parsed.splits;
        self.split_entries = parsed.entries;
        self.split_problems.clear();
        self.recompute_visible_rows();
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Appends a new custom `Split` and persists `splits.json` atomically.
    pub fn create_split(&mut self, entry: SplitEntry) -> Result<(), String> {
        if SplitEntry::is_built_in_id(&entry.id) {
            return Err(format!("\"{}\" is a reserved built-in Split id.", entry.id));
        }
        if self.split_entries.iter().any(|e| e.id == entry.id) {
            return Err(format!("A Split with id \"{}\" already exists.", entry.id));
        }
        let mut next = self.split_entries.clone();
        next.push(entry);
        self.apply_and_persist_split_entries(next)
    }

    /// Updates an existing `Split` entry by `original_id` and persists `splits.json` atomically.
    pub fn update_split(&mut self, original_id: &str, entry: SplitEntry) -> Result<(), String> {
        let Some(pos) = self.split_entries.iter().position(|e| e.id == original_id) else {
            return Err(format!("Split \"{original_id}\" not found."));
        };
        if entry.id != original_id && self.split_entries.iter().any(|e| e.id == entry.id) {
            return Err(format!("A Split with id \"{}\" already exists.", entry.id));
        }
        let was_active = self.active_split_id == original_id;
        let next_id = entry.id.clone();
        let mut next = self.split_entries.clone();
        next[pos] = entry;
        self.apply_and_persist_split_entries(next)?;
        if was_active {
            self.active_split_id = next_id;
            self.recompute_visible_rows();
        }
        Ok(())
    }

    /// Reorders `Split` `id` up (`delta = -1`) or down (`delta = 1`) in `splits.json`.
    /// `Inbox` remains pinned at index `0`.
    pub fn move_split(&mut self, id: &str, delta: isize) -> bool {
        if id == "inbox" || id == "snoozed" || delta == 0 {
            return false;
        }
        let Some(pos) = self.split_entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let min_pos = usize::from(self.split_entries.first().is_some_and(|e| e.id == "inbox"));
        let target = pos as isize + delta;
        if target < min_pos as isize || target >= self.split_entries.len() as isize {
            return false;
        }
        let mut next = self.split_entries.clone();
        next.swap(pos, target as usize);
        self.apply_and_persist_split_entries(next).is_ok()
    }

    /// Removes `Split` `id` from `splits.json` (`inbox` and `snoozed` cannot be deleted).
    pub fn delete_split(&mut self, id: &str) -> bool {
        if id == "inbox" || id == "snoozed" {
            return false;
        }
        let Some(pos) = self.split_entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let mut next = self.split_entries.clone();
        next.remove(pos);
        if self.active_split_id == id {
            self.active_split_id = "inbox".to_string();
        }
        self.apply_and_persist_split_entries(next).is_ok()
    }

    /// Reloads `snippets.json` from `path`, updating `snippets` and `snippet_problems`.
    pub fn reload_snippets_from_path(&mut self, path: &Path) {
        let parsed = load_snippets_file(path);
        self.snippets = parsed.snippets;
        self.snippet_problems = parsed.problems;
        self.version = self.version.wrapping_add(1);
    }

    fn persist_snippets(&self, next: &[Snippet]) -> Result<(), String> {
        if let Some(ref path) = self.snippets_path {
            save_snippets_atomic(path, next).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Creates or updates a [`Snippet`] and persists `snippets.json` atomically.
    pub fn save_snippet(
        &mut self,
        original_trigger: Option<&str>,
        snippet: Snippet,
    ) -> Result<(), String> {
        if !is_valid_trigger(&snippet.trigger) {
            return Err(
                "Trigger must use letters, digits, '-' and '_' only (starting with a letter or digit)."
                    .to_string(),
            );
        }
        let conflict = self.snippets.iter().any(|s| {
            s.trigger.eq_ignore_ascii_case(&snippet.trigger)
                && original_trigger.is_none_or(|orig| !s.trigger.eq_ignore_ascii_case(orig))
        });
        if conflict {
            return Err(format!(
                "A Snippet with trigger \";{}\" already exists.",
                snippet.trigger
            ));
        }
        let mut next = self.snippets.clone();
        if let Some(orig) = original_trigger {
            if let Some(pos) = next
                .iter()
                .position(|s| s.trigger.eq_ignore_ascii_case(orig))
            {
                next[pos] = snippet;
            } else {
                next.push(snippet);
            }
        } else {
            next.push(snippet);
        }
        self.persist_snippets(&next)?;
        self.snippets = next;
        self.snippet_problems.clear();
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Deletes a [`Snippet`] by trigger and persists `snippets.json` atomically.
    pub fn delete_snippet(&mut self, trigger: &str) -> Result<(), String> {
        let mut next = self.snippets.clone();
        let before = next.len();
        next.retain(|s| !s.trigger.eq_ignore_ascii_case(trigger));
        if next.len() == before {
            return Ok(());
        }
        self.persist_snippets(&next)?;
        self.snippets = next;
        self.snippet_problems.clear();
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    fn triage_selected(
        &mut self,
        action: ThreadAction,
        optimistic: impl FnOnce(&ThreadRow) -> Option<ThreadRow>,
        undo_after: Option<ThreadAction>,
        tx: Option<&mut Tx>,
    ) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            return false;
        };

        let is_snooze = matches!(action, ThreadAction::Snooze { .. });
        let updated = optimistic(&row);
        let was_removed = updated.is_none();
        match updated {
            Some(next_row) => {
                if let Some(slot) = self.all_rows.iter_mut().find(|r| r.key == row.key) {
                    *slot = next_row;
                }
            }
            None => {
                self.all_rows.retain(|r| r.key != row.key);
            }
        }
        self.recompute_visible_rows();
        let left_view = was_removed || !self.rows.iter().any(|r| r.key == row.key);

        let change_ids =
            match self
                .store
                .record_action(&row.key, &action, current_epoch_ms(), DELETE_HOLD_MS)
            {
                Ok(res) => res.changes.into_iter().map(|c| c.id).collect(),
                Err(_) => Vec::new(),
            };
        self.pending_status = self.store.pending_status().unwrap_or_default();
        self.undo_stack.push(UndoEntry {
            key: row.key.clone(),
            prev: row.clone(),
            change_ids,
            undo_after,
        });
        if self.undo_stack.len() > MAX_UNDO_STACK {
            let overflow = self.undo_stack.len() - MAX_UNDO_STACK;
            self.undo_stack.drain(..overflow);
        }

        self.prefetcher.invalidate(&row.key);
        if let Some(req) = &self.replay_requester {
            req(&row.account_id);
        }
        if is_snooze && let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        self.version = self.version.wrapping_add(1);

        if left_view {
            if self.reader.is_some() {
                if self.rows.is_empty() {
                    self.close_reader(tx);
                } else {
                    self.open_selected_thread(tx);
                }
                return true;
            }
            if let Some(tx) = tx
                && let Some(next_row) = self.selected_row()
            {
                tx.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", next_row.account_id, next_row.thread_key),
                );
            }
        } else if self.reader.is_some() {
            self.restore_reader_focus_if_needed(tx);
        }
        true
    }

    /// Snoozes `key` until `until_ms`, moving it locally and remotely into `Snoozed`.
    pub fn snooze_thread(&mut self, key: &str, until_ms: i64, mut tx: Option<&mut Tx>) -> bool {
        if self.selected_row().is_some_and(|r| r.key == key) {
            return self.triage_selected(
                ThreadAction::Snooze { until: until_ms },
                |r| {
                    let mut next = r.clone();
                    next.tags.snoozed_until = Some(until_ms);
                    Some(next)
                },
                None,
                tx,
            );
        }
        let Ok(res) = self.store.record_action(
            key,
            &ThreadAction::Snooze { until: until_ms },
            current_epoch_ms(),
            DELETE_HOLD_MS,
        ) else {
            return false;
        };
        if let Some((account_id, _)) = normie_core::domain::parse_thread_key(key)
            && let Some(req) = &self.replay_requester
        {
            req(&account_id);
        }
        if let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        self.prefetcher.invalidate(key);
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        if self.reader.as_ref().is_some_and(|r| r.key == key) {
            if self.rows.is_empty() {
                self.close_reader(tx.as_deref_mut());
            } else {
                self.open_selected_thread(tx);
            }
        } else {
            self.restore_reader_focus_if_needed(tx);
        }
        !res.changes.is_empty() || res.inbox_changed
    }

    /// Unsnoozes the active or selected `Thread`, returning it to the top of the Inbox.
    pub fn unsnooze_selected(&mut self, mut tx: Option<&mut Tx>) -> bool {
        let target = self
            .reader
            .as_ref()
            .map(|r| (r.key.clone(), r.account_id.clone(), r.thread_key.clone()))
            .or_else(|| {
                self.selected_row()
                    .map(|r| (r.key.clone(), r.account_id.clone(), r.thread_key.clone()))
            });
        let Some((key, account_id, thread_key)) = target else {
            return false;
        };
        let Ok(Some(replay_accounts)) =
            self.store
                .wake_snooze(&account_id, &thread_key, current_epoch_ms())
        else {
            return false;
        };
        self.prefetcher.invalidate(&key);
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        if let Some(req) = &self.replay_requester {
            for acct in replay_accounts {
                req(&acct);
            }
        }
        if let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        if self.reader.is_some() && !self.rows.iter().any(|r| r.key == key) {
            if self.rows.is_empty() {
                self.close_reader(tx.as_deref_mut());
            } else {
                self.open_selected_thread(tx);
            }
        } else if self.reader.is_some() {
            self.restore_reader_focus_if_needed(tx);
        }
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Marks the currently selected `Thread` as `Done` in SQLite and queues server replay.
    pub fn mark_selected_done(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Done, |_| None, None, tx)
    }

    /// Toggles Star (`\Flagged`) on the currently selected `Thread` optimistically.
    pub fn toggle_selected_star(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let on = !row.starred;
        self.triage_selected(
            ThreadAction::Star { on },
            |r| {
                let mut next = r.clone();
                next.starred = on;
                Some(next)
            },
            None,
            tx,
        )
    }

    /// Moves the currently selected `Thread` to Trash (`#`) after the undo hold window.
    pub fn delete_selected(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Delete, |_| None, None, tx)
    }

    /// Toggles Read / Unread (`\Seen`) on the currently selected `Thread` optimistically.
    pub fn toggle_selected_read(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let mark_read = row.unread;
        self.triage_selected(
            ThreadAction::Read { on: mark_read },
            |r| {
                let mut next = r.clone();
                next.unread = !mark_read;
                Some(next)
            },
            None,
            tx,
        )
    }

    /// Mutes the selected `Thread` (or unmutes it if already muted).
    pub fn toggle_selected_mute(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        if row.tags.muted {
            return self.unmute_selected(tx);
        }
        self.triage_selected(
            ThreadAction::Mute { on: true },
            |_| None,
            Some(ThreadAction::Mute { on: false }),
            tx,
        )
    }

    /// Applies or removes a `Label` on the currently selected `Thread` optimistically and queues server replay.
    pub fn apply_label_to_selected(&mut self, label: &str, on: bool, tx: Option<&mut Tx>) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(row) = self.selected_row() else {
            return false;
        };
        let moves = self
            .store
            .labels(&row.account_id)
            .map(|ls| ls.moves)
            .unwrap_or(false);
        if moves && !on {
            return false;
        }
        let label_owned = trimmed.to_string();
        self.triage_selected(
            ThreadAction::Label {
                label: label_owned.clone(),
                on,
            },
            move |r| {
                if moves {
                    None
                } else {
                    let mut next = r.clone();
                    if on {
                        if !next.tags.labels.iter().any(|l| l == &label_owned) {
                            next.tags.labels.push(label_owned.clone());
                        }
                    } else {
                        next.tags.labels.retain(|l| l != &label_owned);
                    }
                    Some(next)
                }
            },
            None,
            tx,
        )
    }

    /// Unmutes the currently selected `Thread`.
    pub fn unmute_selected(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(
            ThreadAction::Mute { on: false },
            |r| {
                let mut next = r.clone();
                next.tags.muted = false;
                Some(next)
            },
            Some(ThreadAction::Mute { on: true }),
            tx,
        )
    }

    /// Undoes the most recent triage action both locally and on the server (`z`).
    pub fn undo_last(&mut self, mut tx: Option<&mut Tx>) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };

        let mut replay_accounts: Vec<AccountId> = Vec::new();
        if !entry.change_ids.is_empty()
            && let Ok(res) = self.store.undo_changes(&entry.change_ids)
        {
            if !res.undone {
                let _ = self.refresh_inbox();
                self.pending_status = self.store.pending_status().unwrap_or_default();
                self.push_toast(
                    ToastKind::Error,
                    "Couldn't undo that change because it already reached Trash",
                );
                return false;
            }
            replay_accounts = res.accounts;
        }
        if let Some(after) = entry.undo_after {
            let _ =
                self.store
                    .record_action(&entry.key, &after, current_epoch_ms(), DELETE_HOLD_MS);
        }

        self.prefetcher.invalidate(&entry.key);
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();

        if let Some(idx) = self.rows.iter().position(|r| r.key == entry.key) {
            self.selected = idx;
            if self.reader.is_some() {
                self.open_selected_thread(tx.as_deref_mut());
            } else if let Some(tx_ref) = tx
                && let Some(row) = self.selected_row()
            {
                tx_ref.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", row.account_id, row.thread_key),
                );
            }
        }
        if let Some(req) = &self.replay_requester {
            for acct in replay_accounts {
                req(&acct);
            }
        }
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Routes keyboard events uniformly through Settings/overlay dismissal and the central command registry.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
        if self.settings_open {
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
            if composer::is_cmd_shift_h(ev) {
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

/// Top-level key handler passed to [`AppSpec`].
pub fn on_key(state: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, Some(tx))
}

fn field_of_setup_err(err: &AccountSetupError) -> Option<String> {
    match err {
        AccountSetupError::Field { field, .. } => Some(field.clone()),
        AccountSetupError::Verify(_) | AccountSetupError::Storage(_) => None,
    }
}

fn poll_app(state: &mut NormieApp, _t: f64, tx: &mut Tx) -> bool {
    let outbox_changed = state.poll_outbox_clock(tx);
    let draft_changed = state.poll_draft_autosave(tx);
    outbox_changed || draft_changed
}

/// Top-level view builder passed to [`AppSpec`].
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>) -> El {
    let system_dark = cx.system_dark();
    state.set_last_system_dark(system_dark);
    let palette = state.active_palette(system_dark);
    let titlebar_inset = cx.titlebar_inset();
    if state.settings_open {
        return settings::view(state, palette, system_dark, titlebar_inset);
    }
    let mut root = if let Some(open) = &state.reader {
        reader::view(state, open, palette, titlebar_inset)
    } else {
        let mut inbox_el = inbox::view(state, cx, palette);
        if let Some(toast_el) = toasts::view(state, palette) {
            inbox_el = inbox_el.child(toast_el);
        }
        inbox_el
    };
    if let Some(composer) = &state.composer {
        root = root.child(composer::view(state, composer, palette));
    } else if let Some(toast) = composer::outbox_toast_view(state, palette) {
        root = root.child(toast);
    }
    if state.when_picker.open {
        root = root.child(when_picker::view(state, palette));
    } else if state.palette.open {
        root = root.child(palette::view(state, palette));
    } else if state.label_picker.open {
        root = root.child(label_picker::view(state, palette));
    } else if state.search.open {
        root = root.child(search::view(state, palette));
    } else if state.key_help_open {
        root = root.child(key_help::view(state, palette));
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
