//! Application state, bundled fonts, and keyboard/command routing.

use crate::ui::inbox;
use crate::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode};
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountId, AccountKind, AccountStatus, ThreadRow};
use normie_core::store::{Store, StoreError};
use normie_sync::provider::MailProvider;
use rune::{AppSpec, Cx, El, Key, KeyEvent, Tx};
use std::collections::BTreeMap;
use std::sync::Arc;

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

    /// Routes keyboard events (`j`/`k`, `Down`/`Up`, `e`).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
            return false;
        }
        match &ev.key {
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
    let palette = ThemePalette::resolve(state.color_mode, cx.system_dark());
    inbox::view(state, &palette)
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
