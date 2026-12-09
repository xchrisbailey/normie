//! Application state, bundled fonts, Reader lifecycle, and keyboard/command routing.

use crate::reader::{OpenReader, ReaderHost};
use crate::ui::palette::{PaletteCommandId, filtered_commands};
use crate::ui::theme::ThemePalette;
use crate::ui::{inbox, palette, reader};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::ThreadRow;
use normie_core::reader_cache::ReaderPrefetcher;
use normie_core::store::{Store, StoreError};
use normie_sync::provider::MailProvider;
use rune::{AppHandle, AppSpec, Cx, El, Key, KeyEvent, TextEdit, Tx, el};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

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
    pub rows: Vec<ThreadRow>,
    pub selected: usize,
    pub version: u64,
    pub color_mode: ColorMode,
    pub appearance: Appearance,
    pub reader: Option<OpenReader>,
    pub reader_host: ReaderHost,
    pub palette_open: bool,
    pub palette_query: TextEdit,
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
        let rows = store.unified_inbox(INBOX_LIMIT)?;
        let prefetcher = ReaderPrefetcher::new(store.clone());
        prefetcher.prefetch_adjacent(&rows, 0, PREFETCH_RADIUS);

        Ok(Self {
            store,
            providers,
            prefetcher,
            rows,
            selected: 0,
            version: 1,
            color_mode,
            appearance,
            reader: None,
            reader_host: ReaderHost::new(),
            palette_open: false,
            palette_query: TextEdit::new(""),
            app_handle: None,
        })
    }

    /// Attaches the live [`AppHandle`] so `WKWebView` bridge callbacks and background prefetches
    /// can update `NormieApp` on Rune's UI thread.
    pub fn set_app_handle(&mut self, handle: AppHandle<NormieApp>) {
        self.reader_host.set_app_handle(handle.clone());
        self.app_handle = Some(handle.clone());
        self.prefetcher.set_on_ready(Arc::new(move |key| {
            let key = key.to_string();
            handle.update(move |app, _| {
                app.on_thread_prefetched(&key);
            });
        }));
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

    /// Returns the currently selected [`ThreadRow`], if any.
    pub fn selected_row(&self) -> Option<&ThreadRow> {
        self.rows.get(self.selected)
    }

    /// Moves selection by `delta` (`+1` for `j`/`Down`, `-1` for `k`/`Up`), prefetches adjacent
    /// `Thread`s in the background, and navigates the open Reader if open.
    pub fn move_selection(&mut self, delta: isize, mut tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let max = self.rows.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max as isize) as usize;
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
            let palette = ThemePalette::resolve(self.color_mode, false);
            self.reader_host
                .sync_document(open, &palette, false, self.palette_open);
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
        if let Some(open) = self.reader.as_mut() {
            let summary = format!("{action}:{message_id}:{index}");
            open.last_attachment_event = Some(summary.clone());
            open.status_note = Some(format!(
                "Attachment {action} requested for message {message_id} (part {index})"
            ));
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Marks the Reply action on the active `Thread`.
    pub fn trigger_reply(&mut self) {
        if let Some(open) = self.reader.as_mut() {
            open.status_note = Some("Reply composer scheduled for M5".to_string());
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Opens the Command Palette modal overlay above Inbox or Reader, resigning `WKWebView` focus.
    pub fn open_palette(&mut self, tx: Option<&mut Tx>) {
        self.reader_host.resign_focus();
        self.palette_open = true;
        self.palette_query = TextEdit::new("");
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            tx.focus_when_shown("palette-input", false);
        }
    }

    /// Closes the Command Palette modal overlay.
    pub fn close_palette(&mut self, tx: Option<&mut Tx>) {
        if !self.palette_open {
            return;
        }
        self.palette_open = false;
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            tx.blur();
            if self.reader.is_some() && !self.reader_host.native_view.in_window() {
                tx.wake_after(Duration::from_millis(16));
            }
        }
    }

    /// Executes a Command Palette item and dismisses the overlay.
    pub fn run_palette_command(&mut self, cmd: PaletteCommandId, mut tx: Option<&mut Tx>) {
        self.close_palette(tx.as_deref_mut());
        match cmd {
            PaletteCommandId::OpenSelected => {
                let _ = self.open_selected_thread(tx);
            }
            PaletteCommandId::CloseReader => {
                self.close_reader(tx);
            }
            PaletteCommandId::LoadImages => {
                let _ = self.load_reader_images(false);
            }
            PaletteCommandId::AlwaysLoadImages => {
                let _ = self.load_reader_images(true);
            }
            PaletteCommandId::MarkDone => {
                let _ = self.mark_selected_done(tx);
            }
            PaletteCommandId::NextThread => {
                self.move_selection(1, tx);
            }
            PaletteCommandId::PrevThread => {
                self.move_selection(-1, tx);
            }
            PaletteCommandId::Reply => {
                self.trigger_reply();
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
        if let Some(tx_ref) = tx
            && let Some(next_row) = self.selected_row()
        {
            tx_ref.scroll_into_view_in(
                "inbox-scroll",
                format!("row-{}-{}", next_row.account_id, next_row.thread_key),
            );
        }
        true
    }

    /// Routes keyboard events for Inbox, Reader, and Command Palette modal overlay.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: Option<&mut Tx>) -> bool {
        // Cmd+K toggles the Command Palette from both Inbox and Reader.
        if ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt
            && !ev.mods.shift
            && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("k"))
        {
            if self.palette_open {
                self.close_palette(tx);
            } else {
                self.open_palette(tx);
            }
            return true;
        }

        if self.palette_open {
            match &ev.key {
                Key::Escape => {
                    self.close_palette(tx);
                    return true;
                }
                Key::Enter => {
                    if let Some(first) = filtered_commands(self).into_iter().next() {
                        self.run_palette_command(first.id, tx);
                    } else {
                        self.close_palette(tx);
                    }
                    return true;
                }
                _ => return false,
            }
        }

        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
            return false;
        }

        if self.reader.is_some() {
            match &ev.key {
                Key::Escape => {
                    self.close_reader(tx);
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
                Key::Text(t) if t == " " => {
                    self.reader_host
                        .scroll_page(if ev.mods.shift { -1 } else { 1 });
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
                Key::Text(t) if t == "i" && !ev.mods.shift => self.load_reader_images(false),
                Key::Text(t) if t == "I" || (ev.mods.shift && t.eq_ignore_ascii_case("i")) => {
                    self.load_reader_images(true)
                }
                Key::Text(t) if t == "e" => self.mark_selected_done(tx),
                Key::Text(t) if t == "r" => {
                    self.trigger_reply();
                    true
                }
                _ => false,
            }
        } else {
            match &ev.key {
                Key::Down => {
                    self.move_selection(1, tx);
                    true
                }
                Key::Up => {
                    self.move_selection(-1, tx);
                    true
                }
                Key::Enter => self.open_selected_thread(tx),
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
}

/// Global key capture so `Cmd+K` and `Escape` work cleanly even when a child field has focus.
pub fn on_key_capture(state: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let is_cmd_k = ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.shift
        && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("k"));
    let is_palette_esc = state.palette_open && matches!(&ev.key, Key::Escape | Key::Enter);
    if is_cmd_k || is_palette_esc {
        state.handle_key(ev, Some(tx))
    } else {
        false
    }
}

/// Top-level key handler passed to [`AppSpec`].
pub fn on_key(state: &mut NormieApp, ev: &KeyEvent, tx: &mut Tx) -> bool {
    state.handle_key(ev, Some(tx))
}

/// Top-level view builder passed to [`AppSpec`].
pub fn view(state: &NormieApp, cx: &mut Cx<NormieApp>) -> El {
    let is_dark = match state.color_mode {
        ColorMode::System => cx.system_dark(),
        ColorMode::Dark => true,
        ColorMode::Light => false,
    };
    let palette_tokens = ThemePalette::resolve(state.color_mode, cx.system_dark());
    let base = if let Some(open) = &state.reader {
        reader::view(state, open, &palette_tokens, is_dark)
    } else {
        inbox::view(state, &palette_tokens)
    };

    if state.palette_open {
        el().key("app-layer")
            .w_full()
            .h_full()
            .child(base)
            .child(palette::view(state, &palette_tokens))
    } else {
        base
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
