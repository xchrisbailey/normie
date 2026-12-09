//! Application state, bundled fonts, and keyboard/command routing.

use crate::commands::{color_scheme_of, dispatch_command, sync_native_menu, token_of_key_event};
use crate::ui::inbox;
use crate::ui::key_help;
use crate::ui::palette::{self, PaletteState};
use crate::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountId, AccountKind, AccountStatus, ThreadRow};
use normie_core::keymap::{
    Context, DEFAULT_ACTIONS, KeyResolver, Resolution, ResolvedAction, load_keymap_or_default,
    merge_keymap,
};
use normie_core::store::{Store, StoreError};
use normie_sync::provider::MailProvider;
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{AppHandle, AppSpec, Cx, El, KeyEvent, Tx};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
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
    pub sync_states: BTreeMap<AccountId, AccountSyncStatus>,
    pub credential_store: Option<Arc<dyn CredentialStore>>,
    pub rows: Vec<ThreadRow>,
    pub selected: usize,
    pub version: u64,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
    pub actions: Vec<ResolvedAction>,
    pub resolver: KeyResolver,
    pub keymap_problems: Vec<String>,
    pub palette: PaletteState,
    pub key_help_open: bool,
    pub last_command: Option<String>,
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
        let rows = store.unified_inbox(INBOX_LIMIT)?;
        let merged = merge_keymap(DEFAULT_ACTIONS, None);
        let resolver = KeyResolver::new(&merged.actions, 1000);
        Ok(Self {
            store,
            providers,
            accounts: Vec::new(),
            sign_in_errors: BTreeMap::new(),
            sync_states: BTreeMap::new(),
            credential_store: None,
            rows,
            selected: 0,
            version: 1,
            color_mode,
            appearance,
            actions: merged.actions,
            resolver,
            keymap_problems: merged.problems,
            palette: PaletteState::default(),
            key_help_open: false,
            last_command: None,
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

    /// Updates sync status for `account_id` and bumps `version` to refresh UI badges.
    pub fn set_sync_status(&mut self, account_id: &str, status: AccountSyncStatus) {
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
        let rows = self.store.unified_inbox(INBOX_LIMIT)?;
        self.rows = rows;
        if let Some(key) = selected_key {
            if let Some(idx) = self.rows.iter().position(|r| r.key == key) {
                self.selected = idx;
            } else if !self.rows.is_empty() {
                self.selected = self.selected.min(self.rows.len() - 1);
            } else {
                self.selected = 0;
            }
        } else {
            self.selected = 0;
        }
        self.version = self.version.wrapping_add(1);
        Ok(self.rows.len())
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

    /// Attaches an [`AppHandle<NormieApp>`] for dynamic native menu and color-scheme updates.
    pub fn with_app_handle(mut self, handle: AppHandle<NormieApp>) -> Self {
        self.app_handle = Some(handle);
        self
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

    /// Updates [`ColorMode`] and notifies the attached [`AppHandle`] if present.
    pub fn set_color_mode(&mut self, mode: ColorMode) {
        self.color_mode = mode;
        if let Some(handle) = &self.app_handle {
            handle.set_color_scheme(color_scheme_of(mode));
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

    /// Routes keyboard events uniformly through the central command registry & [`KeyResolver`].
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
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
    let palette = ThemePalette::resolve(state.color_mode, cx.system_dark());
    let mut root = inbox::view(state, &palette);
    if state.palette.open {
        root = root.child(palette::view(state, &palette));
    } else if state.key_help_open {
        root = root.child(key_help::view(state, &palette));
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
