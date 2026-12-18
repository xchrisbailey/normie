//! OS integration: notifications, tray/dock, login items, updater, theme/config reload,
//! the filesystem watcher, and toasts.

use super::*;

impl NormieApp {
    /// Pushes a floating toast notification (status note or rollback error).
    pub fn push_toast(&mut self, kind: ToastKind, text: impl Into<String>) -> u64 {
        self.push_toast_inner(kind, text.into(), false, None)
    }

    /// Pushes a brief floating toast with an `Undo` action button (auto-expires after 5 seconds).
    pub fn push_undo_toast(&mut self, text: impl Into<String>) -> u64 {
        self.push_toast_inner(
            ToastKind::Note,
            text.into(),
            true,
            Some(Instant::now() + Duration::from_secs(5)),
        )
    }

    fn push_toast_inner(
        &mut self,
        kind: ToastKind,
        text: String,
        can_undo: bool,
        expires_at: Option<Instant>,
    ) -> u64 {
        if kind == ToastKind::Note {
            self.toasts.retain(|t| t.kind != ToastKind::Note);
        }
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        self.toasts.push(ToastMessage {
            id,
            kind,
            text,
            can_undo,
            expires_at,
        });
        if self.toasts.len() > 6 {
            let drain = self.toasts.len() - 6;
            self.toasts.drain(..drain);
        }
        self.version = self.version.wrapping_add(1);
        id
    }

    /// Expires any brief auto-dismissing toasts whose deadline has passed.
    pub fn poll_toasts(&mut self) -> bool {
        let now = Instant::now();
        let before = self.toasts.len();
        self.toasts
            .retain(|t| t.expires_at.is_none_or(|deadline| now < deadline));
        let changed = self.toasts.len() != before;
        if changed {
            self.version = self.version.wrapping_add(1);
        }
        changed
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

    /// Attaches or replaces the [`BadgeSink`] and synchronizes the app icon unread badge.
    pub fn set_badge_sink(&mut self, sink: Arc<dyn BadgeSink>) {
        self.badge_sink = sink;
        self.last_badge_count = None;
        self.sync_badge();
    }

    /// Attaches or replaces the [`ScheduledNotificationSink`] and reconciles pending `Snooze` / `Reminder` alerts.
    pub fn set_scheduled_notification_sink(&mut self, sink: Arc<dyn ScheduledNotificationSink>) {
        self.scheduled_notification_sink = sink;
        let _ = self.reconcile_scheduled_notifications();
    }

    /// Reconciles the 64 nearest active future `Snooze` and `Reminder` notifications from SQLite.
    pub fn reconcile_scheduled_notifications(&self) -> usize {
        self.reconcile_scheduled_notifications_at(normie_core::current_epoch_ms())
    }

    /// Clock-injected variant of [`NormieApp::reconcile_scheduled_notifications`] for tests.
    pub fn reconcile_scheduled_notifications_at(&self, now_ms: i64) -> usize {
        reconcile_scheduled_notifications(
            &self.store,
            now_ms,
            self.scheduled_notification_sink.as_ref(),
        )
        .map(|items| items.len())
        .unwrap_or(0)
    }

    /// Returns the unread non-snoozed `Thread` count across the `Unified Inbox`.
    pub fn unread_badge_count(&self) -> usize {
        unread_badge_count(&self.all_rows)
    }

    /// Synchronizes the app icon badge count whenever the unread count changes.
    pub fn sync_badge(&mut self) {
        let count = u32::try_from(self.unread_badge_count()).unwrap_or(u32::MAX);
        if self.last_badge_count == Some(count) {
            return;
        }
        self.last_badge_count = Some(count);
        let _ = self.badge_sink.set_badge(count);
    }

    /// Attaches or replaces the [`TraySink`] and synchronizes the live tray badge and menu.
    #[cfg(target_os = "macos")]
    pub fn set_tray_sink(&mut self, sink: Arc<dyn TraySink>) {
        self.tray_sink = Some(sink);
        self.last_tray_snapshot = None;
        self.sync_tray();
    }

    /// Returns the unread `Thread` count across the `Unified Inbox` shown on the menu-bar badge.
    #[cfg(target_os = "macos")]
    pub fn tray_unread_count(&self) -> usize {
        tray_unread_count(&self.all_rows)
    }

    /// Synchronizes the menu-bar tray title and menu items whenever unread count or update readiness changes.
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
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
        #[cfg(target_os = "macos")]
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
            #[cfg(target_os = "macos")]
            handle.set_dock_icon(true);
            handle.open();
        }
    }

    /// Applies default launch-at-login registration on packaged startup (`docs/adr/0002-no-backend.md`).
    ///
    /// When `is_packaged` is `true`, if the user has not disabled launch-at-login and the system
    /// login item is not yet registered (`Disabled`), registers it while ignoring benign errors.
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
    pub fn toggle_launch_at_login(&mut self) -> bool {
        let target = !self.login_item_status.is_enabled();
        self.set_launch_at_login(target)
    }

    /// Sets launch-at-login registration to `enabled` (off the UI thread when `app_handle` is live).
    #[cfg(target_os = "macos")]
    pub fn set_launch_at_login(&mut self, enabled: bool) -> bool {
        self.request_launch_at_login(enabled, false)
    }

    /// Toggles launch-at-login from a command, where no Settings row shows the outcome, so a
    /// toast announces it.
    #[cfg(target_os = "macos")]
    pub fn toggle_launch_at_login_announced(&mut self) -> bool {
        let target = !self.login_item_status.is_enabled();
        self.request_launch_at_login(target, true)
    }

    #[cfg(target_os = "macos")]
    fn request_launch_at_login(&mut self, enabled: bool, announce: bool) -> bool {
        self.login_item_note = None;
        if let Some(handle) = self.app_handle.clone() {
            let backend = Arc::clone(&self.login_item_backend);
            std::thread::spawn(move || {
                let res = backend.set_enabled(enabled);
                handle.update(move |app, _| {
                    app.finish_launch_at_login(enabled, res, announce);
                });
            });
            true
        } else {
            let res = self.login_item_backend.set_enabled(enabled);
            self.finish_launch_at_login(enabled, res, announce)
        }
    }

    #[cfg(target_os = "macos")]
    fn finish_launch_at_login(
        &mut self,
        requested: bool,
        res: Result<LoginItemStatus, rune::login_item::LoginItemError>,
        announce: bool,
    ) -> bool {
        let ok = self.apply_login_item_result(requested, res);
        if announce {
            let status = self.login_item_status;
            if ok && status.is_enabled() == requested {
                let state = if requested { "on" } else { "off" };
                self.push_toast(ToastKind::Note, format!("Start at login is {state}"));
            } else {
                let why = crate::shell::login_item_note(status, self.login_item_note.as_deref());
                self.push_toast(
                    ToastKind::Error,
                    format!("Start at login didn't change. {why}"),
                );
            }
        }
        ok
    }

    #[cfg(target_os = "macos")]
    pub(super) fn apply_login_item_result(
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
    #[cfg(target_os = "macos")]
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
        self.on_arrived_threads_at(arrived_keys, normie_core::current_epoch_ms())
    }

    /// Clock-injected variant of [`NormieApp::on_arrived_threads`] for deterministic tests.
    pub fn on_arrived_threads_at(&mut self, arrived_keys: &[String], now_ms: i64) -> usize {
        self.note_mail_check_arrivals(arrived_keys.iter().collect::<HashSet<_>>().len());
        let emitted = notify_arrived_threads(
            &self.store,
            &self.splits,
            Some(&self.all_rows),
            arrived_keys,
            &mut self.recent_notifications,
            now_ms,
            self.notification_sink.as_ref(),
        );
        self.sync_badge();
        emitted
    }

    /// Brings Normie to focus / reopens the window and opens the clicked notification's `Thread`.
    pub fn on_notification_clicked(&mut self, thread_key: &str, mut tx: Option<&mut Tx>) -> bool {
        self.reopen_main_window(tx.as_deref_mut());
        self.settings_open = false;
        self.composer = None;
        self.close_overlays(tx.as_deref_mut());

        if !self.all_rows.iter().any(|r| r.key == thread_key) {
            let _ = self.refresh_inbox();
        }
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
    #[cfg(target_os = "macos")]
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

    /// Applies an [`UpdateState`] transition to UI state and updates the quiet status note.
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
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

    /// Returns whether the last rendered Rune frame reported dark system appearance.
    pub fn last_system_dark(&self) -> bool {
        self.last_system_dark.load(Ordering::Relaxed)
    }

    /// Updates `last_system_dark` (called from `view` and tests).
    pub fn set_last_system_dark(&self, dark: bool) {
        self.last_system_dark.store(dark, Ordering::Relaxed);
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

    pub(super) fn sync_native_color_scheme(&self) {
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

    /// Applies debounced filesystem reload events from [`normie_core::watcher::ConfigWatcher`].
    /// Returns `true` if UI-visible state changed.
    #[cfg(target_os = "macos")]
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

    pub(super) fn persist_settings(&self) {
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
}
