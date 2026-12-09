//! Application state, bundled fonts, theme resolution, and keyboard/command routing.

use crate::commands::{color_scheme_of, dispatch_command, sync_native_menu, token_of_key_event};
use crate::ui::inbox;
use crate::ui::key_help;
use crate::ui::palette::{self, PaletteState};
use crate::ui::settings::{self, SettingsTab};
use crate::ui::theme::ThemePalette;
use crate::updater::{UpdateState, Updater, UpdaterConfig, update_note};
use normie_core::config::{
    Appearance, ColorMode, Settings, load_settings_or_default, save_settings_atomic,
};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountId, AccountKind, AccountStatus, ThreadRow};
use normie_core::keymap::{
    Context, DEFAULT_ACTIONS, KeyResolver, Resolution, ResolvedAction, load_keymap_or_default,
    merge_keymap,
};
use normie_core::store::{Store, StoreError};
use normie_core::themes::{
    ActiveTheme, DEFAULT_THEME, ThemeChoice, ThemeList, ThemeStore, ThemeType,
};
use normie_core::watcher::WatchEvent;
use normie_sync::provider::MailProvider;
use rune::{AppHandle, AppSpec, ColorScheme, Cx, El, Key, KeyEvent, Tx};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Default `Unified Inbox` query limit.
pub const INBOX_LIMIT: usize = 5000;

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
    pub app_handle: Option<AppHandle<NormieApp>>,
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
        let rows = store.unified_inbox(INBOX_LIMIT)?;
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
            app_handle: None,
            updater: Updater::new(UpdaterConfig::from_env()),
            update_state: UpdateState::Idle,
            update_note: None,
            update_history: Vec::new(),
            last_opened_url: None,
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

    /// Attaches an [`AppHandle<NormieApp>`] for dynamic native menu and color-scheme updates.
    pub fn with_app_handle(mut self, handle: AppHandle<NormieApp>) -> Self {
        self.set_app_handle(handle);
        self
    }

    /// Attaches `keymap.json` path for live hot-reloading.
    pub fn with_keymap_path(mut self, path: PathBuf) -> Self {
        self.keymap_path = Some(path);
        self
    }

    /// Attaches an [`AppHandle`] for syncing native macOS appearance and menus.
    pub fn set_app_handle(&mut self, handle: AppHandle<NormieApp>) {
        self.app_handle = Some(handle);
        self.sync_native_color_scheme();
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

    /// Active keyboard/command context (`List` in the Unified Inbox).
    pub fn active_context(&self) -> Context {
        Context::List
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

    /// Opens the Settings panel on `tab`.
    pub fn open_settings(&mut self, tab: SettingsTab) {
        self.settings_tab = tab;
        self.settings_open = true;
    }

    /// Closes the Settings panel.
    pub fn close_settings(&mut self) {
        self.settings_open = false;
    }

    /// Toggles the Settings panel open/closed.
    pub fn toggle_settings(&mut self) {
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

    /// Moves selection to `index` (clamped to valid bounds) and scrolls into view.
    pub fn select_index(&mut self, index: usize, tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let next = index.min(self.rows.len() - 1);
        if next != self.selected {
            self.selected = next;
            if let Some(tx) = tx
                && let Some(row) = self.selected_row()
            {
                tx.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", row.account_id, row.thread_key),
                );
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

    /// Opens or closes the `Cmd+K` Command Palette overlay.
    pub fn toggle_palette(&mut self, _tx: Option<&mut Tx>) {
        self.palette.open = !self.palette.open;
        self.palette.query.clear();
        self.palette.selected = 0;
        if self.palette.open {
            self.key_help_open = false;
        }
        self.resolver.reset();
    }

    /// Opens or closes the `?` keyboard shortcut help overlay.
    pub fn toggle_key_help(&mut self, _tx: Option<&mut Tx>) {
        self.key_help_open = !self.key_help_open;
        if self.key_help_open {
            self.palette.open = false;
            self.palette.query.clear();
            self.palette.selected = 0;
        }
        self.resolver.reset();
    }

    /// Dismisses any open modal overlay (`Palette` or `KeyHelp`).
    pub fn close_overlays(&mut self, _tx: Option<&mut Tx>) {
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.key_help_open = false;
        self.resolver.reset();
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
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
        self.version = self.version.wrapping_add(1);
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

    /// Routes keyboard events uniformly through Settings shortcuts and the central command registry.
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
    let mut root = inbox::view(state, palette);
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
