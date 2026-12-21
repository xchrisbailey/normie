//! `Thread` reader lifecycle, remote images, attachments, and prefetch coordination.

use super::*;

impl NormieApp {
    /// Opens `row` in the Reader (works both for Inbox rows and archived/server Search results).
    pub fn open_thread_row(&mut self, row: ThreadRow, tx: Option<&mut Tx>) -> bool {
        self.pull_refresh.reset_if_idle();
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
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

        if row.unread {
            self.mark_thread_read_on_open(&row.key, &row.account_id);
        }

        let can_remind = self
            .store
            .latest_sent_message_id(&row.account_id, &row.thread_key)
            .ok()
            .flatten()
            .is_some();
        let reminder_due_at = self
            .store
            .reminder_due_for_thread(&row.account_id, &row.thread_key)
            .ok()
            .flatten();

        self.reader = Some(OpenReader {
            key: row.key,
            account_id: row.account_id,
            thread_key: row.thread_key,
            subject: row.subject,
            doc,
            session_allowed_messages: HashSet::new(),
            last_attachment_event: None,
            status_note: None,
            can_remind,
            reminder_due_at,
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

    fn mark_thread_read_on_open(&mut self, key: &str, account_id: &str) {
        if let Some(slot) = self.all_rows.iter_mut().find(|r| r.key == key) {
            slot.unread = false;
        }
        if let Some(slot) = self.rows.iter_mut().find(|r| r.key == key) {
            slot.unread = false;
        }
        #[cfg(target_os = "macos")]
        self.sync_tray();
        self.sync_badge();

        match self.store.record_action(
            key,
            &ThreadAction::Read { on: true },
            normie_core::current_epoch_ms(),
            DELETE_HOLD_MS,
        ) {
            Ok(res) => {
                self.pending_status = self.store.pending_status().unwrap_or_default();
                if !res.changes.is_empty()
                    && let Some(req) = &self.replay_requester
                {
                    req(account_id);
                }
            }
            Err(err) => {
                eprintln!("[normie-reader] mark read on open failed for {key}: {err}");
            }
        }
    }

    /// Closes the active Reader, returning focus cleanly to Rune's content view.
    pub fn close_reader(&mut self, tx: Option<&mut Tx>) {
        if self.reader.is_none() {
            return;
        }
        self.reader_more_open = false;
        self.reader_host.resign_focus();
        self.reader_host.clear_loaded();
        self.reader = None;
        self.version = self.version.wrapping_add(1);
        self.resolver.reset();
        if let Some(tx) = tx {
            tx.blur();
        }
    }

    /// Opens the mobile Reader `More` action sheet, hiding/resigning `WKWebView` above it.
    pub fn open_reader_more(&mut self, _tx: Option<&mut Tx>) {
        if self.reader.is_none() {
            return;
        }
        self.reader_host.resign_focus();
        self.reader_more_open = true;
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
    }

    /// Dismisses the mobile Reader `More` action sheet and restores Reader focus.
    pub fn close_reader_more(&mut self, tx: Option<&mut Tx>) {
        if !self.reader_more_open {
            return;
        }
        self.reader_more_open = false;
        self.version = self.version.wrapping_add(1);
        self.restore_reader_focus_if_needed(tx);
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
        self.handle_reader_attachment_with_tx(action, message_id, index, None);
    }

    /// Handles an attachment Open/Save click with an optional Rune [`Tx`] (used on iOS for share sheets).
    pub fn handle_reader_attachment_with_tx(
        &mut self,
        action: &str,
        message_id: i64,
        index: usize,
        tx: Option<&mut Tx>,
    ) {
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
            "save" => {
                if cfg!(target_os = "ios") && self.attachments.uses_system_save_chooser() {
                    match self.attachments.stage_attachment_file(&content) {
                        Ok(staged) => {
                            if let Some(tx) = tx {
                                let name_for_cb = display_name.clone();
                                tx.share(
                                    rune::Share::new().file(&staged).title(&display_name),
                                    "reader-webview",
                                    move |app: &mut NormieApp, res, _| {
                                        if let Some(open) = app.reader.as_mut() {
                                            open.status_note = Some(match res {
                                                Ok(Some(_)) => format!("Shared {name_for_cb}"),
                                                Ok(None) => {
                                                    format!("Cancelled sharing {name_for_cb}")
                                                }
                                                Err(err) => format!(
                                                    "Couldn't share \"{name_for_cb}\": {err}"
                                                ),
                                            });
                                            app.version = app.version.wrapping_add(1);
                                        }
                                    },
                                );
                                format!("Sharing {display_name}…")
                            } else {
                                match crate::attachments::ios_share_file(&staged) {
                                    Ok(()) => format!("Shared {display_name}"),
                                    Err(err) => format!("Couldn't save \"{display_name}\": {err}"),
                                }
                            }
                        }
                        Err(err) => format!("Couldn't save \"{display_name}\": {err}"),
                    }
                } else {
                    match self.attachments.save_attachment(&content) {
                        Ok(Some(dest)) => format!("Saved {}", dest.display()),
                        Ok(None) => {
                            self.version = self.version.wrapping_add(1);
                            return;
                        }
                        Err(err) => format!("Couldn't save \"{display_name}\": {err}"),
                    }
                }
            }
            _ => return,
        };

        if let Some(open) = self.reader.as_mut() {
            open.status_note = Some(note);
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Reloads the currently open Reader document from SQLite when its bodies/messages change.
    ///
    /// Preserves session-unlocked remote images and skips re-rendering when the prepared
    /// document and reminder metadata are unchanged (avoiding WebView flicker on flag-only updates).
    pub(super) fn reload_open_reader_from_store(&mut self) -> bool {
        let Some((key, account_id, thread_key, subject, session_allowed)) =
            self.reader.as_ref().map(|open| {
                (
                    open.key.clone(),
                    open.account_id.clone(),
                    open.thread_key.clone(),
                    open.subject.clone(),
                    open.session_allowed_messages.clone(),
                )
            })
        else {
            return false;
        };

        self.prefetcher.invalidate(&key);
        let Ok(mut fresh_doc) = self
            .prefetcher
            .open_sync(&account_id, &thread_key, &subject)
        else {
            return false;
        };
        for m in &mut fresh_doc.messages {
            if session_allowed.contains(&m.id) {
                let _ = m.sanitized_html(true);
            }
        }

        let can_remind = self
            .store
            .latest_sent_message_id(&account_id, &thread_key)
            .ok()
            .flatten()
            .is_some();
        let reminder_due_at = self
            .store
            .reminder_due_for_thread(&account_id, &thread_key)
            .ok()
            .flatten();

        let changed = if let Some(open) = self.reader.as_mut()
            && open.key == key
        {
            if open.doc.as_ref() == Some(&fresh_doc)
                && open.can_remind == can_remind
                && open.reminder_due_at == reminder_due_at
            {
                return false;
            }
            open.doc = Some(fresh_doc);
            open.can_remind = can_remind;
            open.reminder_due_at = reminder_due_at;
            open.render_revision = open.render_revision.wrapping_add(1);
            true
        } else {
            false
        };
        if !changed {
            return false;
        }
        if let Some(open) = self.reader.as_ref() {
            let palette = self.active_palette(self.last_system_dark());
            self.reader_host
                .sync_document(open, palette, self.has_modal_overlay());
        }
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Invalidates cached Reader documents for `keys` and reloads the active Reader if affected.
    pub fn on_threads_changed(&mut self, keys: &[String]) {
        for key in keys {
            self.prefetcher.invalidate(key);
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|open| keys.iter().any(|k| k == &open.key))
        {
            let _ = self.reload_open_reader_from_store();
        }
    }

    /// Refreshes the open Reader if a background prefetch completed for its active `Thread`.
    pub fn on_thread_prefetched(&mut self, key: &str) {
        let should_reload = self.reader.as_ref().is_some_and(|open| {
            open.key == key
                && open
                    .doc
                    .as_ref()
                    .is_none_or(PreparedThread::has_pending_bodies)
        });
        if !should_reload {
            return;
        }
        let Some(doc) = self.prefetcher.get(key) else {
            return;
        };
        let updated = if let Some(open) = self.reader.as_mut()
            && open.key == key
        {
            open.doc = Some(doc);
            open.render_revision = open.render_revision.wrapping_add(1);
            true
        } else {
            false
        };
        if updated {
            if let Some(open) = self.reader.as_ref() {
                let palette = self.active_palette(self.last_system_dark());
                self.reader_host
                    .sync_document(open, palette, self.has_modal_overlay());
            }
            self.version = self.version.wrapping_add(1);
        }
    }
}
