//! Application state, bundled fonts, theme resolution, and keyboard/command routing.

use crate::ui::inbox;
use crate::ui::settings::{self, SettingsTab};
use crate::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode, Settings, load_settings_or_default, save_settings_atomic};
use normie_core::domain::ThreadRow;
use normie_core::store::{Store, StoreError};
use normie_core::themes::{ActiveTheme, DEFAULT_THEME, ThemeChoice, ThemeList, ThemeStore, ThemeType};
use normie_core::watcher::WatchEvent;
use normie_sync::provider::MailProvider;
use rune::{AppHandle, AppSpec, ColorScheme, Cx, El, Key, KeyEvent, Tx};
use std::path::PathBuf;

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
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub app_handle: Option<AppHandle<NormieApp>>,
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

        Ok(Self {
            store,
            providers,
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
            settings_open: false,
            settings_tab: SettingsTab::Appearance,
            app_handle: None,
        })
    }

    /// Attaches an [`AppHandle`] for syncing native macOS appearance when `ColorMode` changes.
    pub fn set_app_handle(&mut self, handle: AppHandle<NormieApp>) {
        self.app_handle = Some(handle);
        self.sync_native_color_scheme();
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
                ColorMode::System => ColorScheme::System,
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

    /// Updates `Color Mode` while keeping the selected `Theme`, persisting atomically.
    pub fn set_color_mode(&mut self, mode: ColorMode, system_dark: bool, tx: Option<&mut Tx>) {
        let id = self.theme_id.clone();
        self.choose_theme(&id, mode, system_dark, tx);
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
                            changed = true;
                        }
                    }
                }
                WatchEvent::ThemesChanged => {
                    reload_themes = true;
                    changed = true;
                }
                WatchEvent::SplitsChanged
                | WatchEvent::KeymapChanged
                | WatchEvent::SnippetsChanged => {}
            }
        }

        if changed && let Some(tx_ref) = tx {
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

    /// Moves selection by `delta` (`+1` for `j`/`Down`, `-1` for `k`/`Up`) and scrolls into view.
    pub fn move_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let max = self.rows.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max as isize) as usize;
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

    /// Routes keyboard events (`Cmd+,` / `,` for Settings, `Escape` to close Settings,
    /// `j`/`k`/`Up`/`Down`/`e` in `Unified Inbox`).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
        if ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && matches!(&ev.key, Key::Text(t) if t == ",")
        {
            self.toggle_settings();
            return true;
        }

        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
            return false;
        }

        if self.settings_open {
            if matches!(ev.key, Key::Escape) {
                self.close_settings();
                return true;
            }
            return false;
        }

        match &ev.key {
            Key::Text(t) if t == "," => {
                self.open_settings(SettingsTab::Appearance);
                true
            }
            Key::Down => {
                self.move_selection(1, tx);
                true
            }
            Key::Up => {
                self.move_selection(-1, tx);
                true
            }
            Key::Text(t) if t == "j" => {
                self.move_selection(1, tx);
                true
            }
            Key::Text(t) if t == "k" => {
                self.move_selection(-1, tx);
                true
            }
            Key::Text(t) if t == "e" => self.mark_selected_done(tx),
            _ => false,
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
        settings::view(state, palette, system_dark)
    } else {
        inbox::view(state, palette)
    }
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
