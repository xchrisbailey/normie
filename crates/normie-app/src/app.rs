//! Application state, bundled fonts, theme resolution, Reader lifecycle, and command routing.

use crate::attachments::{AttachmentError, AttachmentService, safe_filename};
use crate::commands::{
    active_context as resolve_active_context, color_scheme_of, dispatch_command, sync_native_menu,
    token_of_key_event,
};
use crate::reader::{OpenReader, ReaderHost};
use crate::ui::palette::{self, PaletteState};
use crate::ui::settings::{self, SettingsTab};
use crate::ui::theme::ThemePalette;
use crate::ui::{inbox, key_help, reader};
use normie_core::config::{
    Appearance, ColorMode, Settings, load_settings_or_default, save_settings_atomic,
};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountId, AccountKind, AccountStatus, ThreadRow};
use normie_core::keymap::{
    Context, DEFAULT_ACTIONS, KeyResolver, Resolution, ResolvedAction, load_keymap_or_default,
    merge_keymap,
};
use normie_core::reader_cache::ReaderPrefetcher;
use normie_core::store::{Store, StoreError};
use normie_core::themes::{
    ActiveTheme, DEFAULT_THEME, ThemeChoice, ThemeList, ThemeStore, ThemeType,
};
use normie_core::watcher::WatchEvent;
use normie_sync::provider::MailProvider;
use rune::{AppHandle, AppSpec, ColorScheme, Cx, El, Key, KeyEvent, Tx};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default `Unified Inbox` query limit.
pub const INBOX_LIMIT: usize = 5000;
/// Number of adjacent `Thread`s prefetched around the active selection.
pub const PREFETCH_RADIUS: usize = 4;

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

/// Top-level Rune application state for Normie.
pub struct NormieApp {
    pub store: Store,
    pub providers: Vec<Box<dyn MailProvider>>,
    pub prefetcher: ReaderPrefetcher,
    pub accounts: Vec<Account>,
    pub sign_in_errors: BTreeMap<AccountId, String>,
    pub credential_store: Option<Arc<dyn CredentialStore>>,
    pub rows: Vec<ThreadRow>,
    pub selected: usize,
    pub version: u64,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
    pub theme_id: String,
    pub theme_store: ThemeStore,
    pub theme_list: ThemeList,
    pub active_light: ActiveTheme,
    pub active_dark: ActiveTheme,
    pub palette_light: ThemePalette,
    pub palette_dark: ThemePalette,
    pub settings_path: Option<PathBuf>,
    pub keymap_path: Option<PathBuf>,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub actions: Vec<ResolvedAction>,
    pub resolver: KeyResolver,
    pub keymap_problems: Vec<String>,
    pub palette: PaletteState,
    pub key_help_open: bool,
    pub last_command: Option<String>,
    pub reader: Option<OpenReader>,
    pub reader_host: ReaderHost,
    pub attachments: AttachmentService,
    pub app_handle: Option<AppHandle<NormieApp>>,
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
        let rows = store.unified_inbox(INBOX_LIMIT)?;
        let prefetcher = ReaderPrefetcher::new(store.clone());
        prefetcher.prefetch_adjacent(&rows, 0, PREFETCH_RADIUS);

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

        Ok(Self {
            store,
            providers,
            prefetcher,
            accounts: Vec::new(),
            sign_in_errors: BTreeMap::new(),
            credential_store: None,
            rows,
            selected: 0,
            version: 1,
            color_mode,
            appearance,
            theme_id,
            theme_store,
            theme_list,
            active_light,
            active_dark,
            palette_light,
            palette_dark,
            settings_path,
            keymap_path: None,
            settings_open: false,
            settings_tab: SettingsTab::Appearance,
            actions: merged.actions,
            resolver,
            keymap_problems: merged.problems,
            palette: PaletteState::default(),
            key_help_open: false,
            last_command: None,
            reader: None,
            reader_host: ReaderHost::new(),
            attachments: AttachmentService::default(),
            app_handle: None,
            started_at: Instant::now(),
        })
    }

    /// Attaches [`Account`] records to [`NormieApp`].
    pub fn with_accounts(mut self, accounts: Vec<Account>) -> Self {
        self.accounts = accounts;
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

    /// Overrides the [`AttachmentService`] used for Open/Save actions in tests or custom hosts.
    pub fn with_attachment_service(mut self, service: AttachmentService) -> Self {
        self.attachments = service;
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

    /// Whether any modal overlay (`Palette`, `KeyHelp`, or `Settings`) currently covers the base view.
    pub fn has_modal_overlay(&self) -> bool {
        self.palette.open || self.key_help_open || self.settings_open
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
    pub fn retry_sign_in(&mut self, account_id: &str) -> bool {
        let Some(acct) = self.accounts.iter_mut().find(|a| a.id == account_id) else {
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
                acct.status = AccountStatus::Connected;
                self.sign_in_errors.remove(account_id);
                self.version = self.version.wrapping_add(1);
                true
            }
            AccountKind::Gmail | AccountKind::Imap => {
                self.sign_in_errors.insert(
                    account_id.to_string(),
                    "Interactive OAuth/IMAP re-authentication is not yet wired".to_string(),
                );
                self.version = self.version.wrapping_add(1);
                false
            }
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
        self.settings_open = false;
    }

    /// Toggles the Settings panel open/closed.
    pub fn toggle_settings(&mut self) {
        if !self.settings_open {
            self.reader_host.resign_focus();
        }
        self.settings_open = !self.settings_open;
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
                WatchEvent::SplitsChanged | WatchEvent::SnippetsChanged => {}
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
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);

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
            let palette = self.active_palette(false);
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

    /// Marks the Reply action on the active `Thread`.
    pub fn trigger_reply(&mut self) {
        if let Some(open) = self.reader.as_mut() {
            open.status_note = Some("Reply composer scheduled for M5".to_string());
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Opens or closes the `Cmd+K` Command Palette overlay, resigning `WKWebView` focus on open.
    pub fn toggle_palette(&mut self, tx: Option<&mut Tx>) {
        self.palette.open = !self.palette.open;
        self.palette.query.clear();
        self.palette.selected = 0;
        if self.palette.open {
            self.reader_host.resign_focus();
            self.key_help_open = false;
        } else if let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
        self.resolver.reset();
    }

    /// Opens or closes the `?` keyboard shortcut help overlay, resigning `WKWebView` focus on open.
    pub fn toggle_key_help(&mut self, tx: Option<&mut Tx>) {
        self.key_help_open = !self.key_help_open;
        if self.key_help_open {
            self.reader_host.resign_focus();
            self.palette.open = false;
            self.palette.query.clear();
            self.palette.selected = 0;
        } else if let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
        self.resolver.reset();
    }

    /// Dismisses any open modal overlay (`Palette` or `KeyHelp`).
    pub fn close_overlays(&mut self, tx: Option<&mut Tx>) {
        let was_open = self.palette.open || self.key_help_open;
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.key_help_open = false;
        self.resolver.reset();
        if was_open && let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
    }

    /// Marks the currently selected `Thread` as `Done` in SQLite and removes it from the list.
    pub fn mark_selected_done(&mut self, tx: Option<&mut Tx>) -> bool {
        if self.selected >= self.rows.len() {
            return false;
        }
        let removed = self.rows.remove(self.selected);
        let _ = self
            .store
            .mark_done(&removed.account_id, &removed.thread_key);
        self.prefetcher.invalidate(&removed.key);
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
        self.version = self.version.wrapping_add(1);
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
        true
    }

    /// Routes keyboard events uniformly through Settings/overlay dismissal and the central command registry.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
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
                self.close_settings();
                return true;
            }
            return false;
        }

        if (self.palette.open || self.key_help_open)
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt
            && matches!(ev.key, Key::Escape)
        {
            self.close_overlays(tx);
            return true;
        }

        if !self.palette.open
            && !self.key_help_open
            && !ev.mods.cmd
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

/// Top-level view builder passed to [`AppSpec`].
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>) -> El {
    let system_dark = cx.system_dark();
    let palette = state.active_palette(system_dark);
    if state.settings_open {
        return settings::view(state, palette, system_dark);
    }
    let mut root = if let Some(open) = &state.reader {
        reader::view(state, open, palette)
    } else {
        inbox::view(state, palette)
    };
    if state.palette.open {
        root = root.child(palette::view(state, palette));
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
        on_key: Some(on_key),
        ..AppSpec::new("Normie", (1280.0, 820.0), init, view)
    }
}
