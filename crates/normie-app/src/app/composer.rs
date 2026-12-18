//! Composer lifecycle, draft autosave, attachments, `Outbox` send/send-later, and snippets.

use super::*;

/// Coalesced Rune [`WakeKey`] used for debounced Composer draft autosave.
const DRAFT_AUTOSAVE_WAKE: WakeKey = WakeKey::new(169);

/// Returns whether any `Outbox` item is currently sending or within the short Undo Send hold window
/// (distinguishing immediate sends from `Send Later` schedules).
pub fn has_pending_immediate_outbox_items(items: &[OutboxItem]) -> bool {
    items.iter().any(|item| {
        item.state == OutboxState::Sending
            || (item.state == OutboxState::Queued && item.send_at - item.created_at <= 60_000)
    })
}

impl NormieApp {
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
        self.reader_more_open = false;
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

    pub(super) fn open_compose_with_kind(&mut self, kind: ReplyKind, _tx: Option<&mut Tx>) {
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
        self.reader_more_open = false;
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
        let now_ms = normie_core::current_epoch_ms();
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
        let mut total_bytes: usize = self
            .composer
            .as_ref()
            .map(|c| {
                c.attachments
                    .iter()
                    .map(|a| a.size_bytes.unwrap_or(0) as usize)
                    .sum()
            })
            .unwrap_or(0);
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
                }
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
        self.finish_composer_attach(new_payloads, first_err, tx)
    }

    /// Materializes picked Rune [`rune::FileHandle`]s into the app-managed staging area
    /// and attaches them to the active Composer.
    pub fn attach_composer_handles(
        &mut self,
        handles: &[rune::FileHandle],
        tx: Option<&mut Tx>,
    ) -> usize {
        if self.composer.is_none() || handles.is_empty() {
            if let Some(c) = self.composer.as_mut() {
                c.drop_hover = false;
            }
            return 0;
        }
        let mut total_bytes: usize = self
            .composer
            .as_ref()
            .map(|c| {
                c.attachments
                    .iter()
                    .map(|a| a.size_bytes.unwrap_or(0) as usize)
                    .sum()
            })
            .unwrap_or(0);
        let mut first_err: Option<String> = None;
        let mut new_payloads = Vec::new();
        for handle in handles {
            if let Some(size) = handle.size()
                && total_bytes + size as usize > MAX_ATTACHMENT_BYTES
            {
                first_err.get_or_insert_with(|| "Attachments exceed the 25 MB limit.".to_string());
                break;
            }
            match self.attachments.stage_composer_handle(handle) {
                Ok(payload) => {
                    let size = payload.size_bytes.unwrap_or(0) as usize;
                    if total_bytes + size > MAX_ATTACHMENT_BYTES {
                        self.attachments.remove_staged_file(&payload);
                        first_err.get_or_insert_with(|| {
                            "Attachments exceed the 25 MB limit.".to_string()
                        });
                        break;
                    }
                    total_bytes += size;
                    new_payloads.push(payload);
                }
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
        self.finish_composer_attach(new_payloads, first_err, tx)
    }

    fn finish_composer_attach(
        &mut self,
        new_payloads: Vec<AttachmentPayload>,
        first_err: Option<String>,
        tx: Option<&mut Tx>,
    ) -> usize {
        let added = new_payloads.len();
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

    /// Opens the native file chooser (`UIDocumentPickerViewController` via Rune `Tx::pick_files`
    /// on iOS, `NSOpenPanel` on macOS, or an injected test stub) and attaches selected files.
    pub fn pick_composer_attachments(&mut self, tx: Option<&mut Tx>) -> usize {
        if self.composer.is_none() {
            return 0;
        }
        if !self.attachments.uses_system_open_chooser() {
            return match self.attachments.choose_attachments() {
                Ok(paths) => self.attach_composer_paths(&paths, tx),
                Err(err) => {
                    if let Some(c) = self.composer.as_mut() {
                        c.error = Some(err);
                    }
                    self.version = self.version.wrapping_add(1);
                    0
                }
            };
        }
        if self.attachments.uses_rune_file_picker() {
            if let Some(tx) = tx {
                tx.pick_files(
                    rune::FileDialogOptions {
                        title: "Attach Files".to_string(),
                        ..Default::default()
                    },
                    |app: &mut NormieApp, res, tx| match res {
                        Ok(Some(handles)) => {
                            app.attach_composer_handles(&handles, Some(tx));
                        }
                        Ok(None) => {}
                        Err(err) => {
                            if let Some(c) = app.composer.as_mut() {
                                c.error = Some(err.to_string());
                            }
                            app.version = app.version.wrapping_add(1);
                        }
                    },
                );
                return 0;
            }
            if let Some(c) = self.composer.as_mut() {
                c.error = Some("file picker requires an active UI transaction".to_string());
            }
            self.version = self.version.wrapping_add(1);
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

    /// Opens the native photo library picker (`PHPickerViewController` via Rune `Tx::pick_photos`
    /// on iOS, or an injected test stub) and attaches selected photos.
    pub fn pick_composer_photos(&mut self, tx: Option<&mut Tx>) -> usize {
        if self.composer.is_none() {
            return 0;
        }
        if !self.attachments.uses_system_photo_chooser() {
            return match self.attachments.choose_photos() {
                Ok(handles) => self.attach_composer_handles(&handles, tx),
                Err(err) => {
                    if let Some(c) = self.composer.as_mut() {
                        c.error = Some(err);
                    }
                    self.version = self.version.wrapping_add(1);
                    0
                }
            };
        }
        if let Some(tx) = tx {
            tx.pick_photos(
                rune::PhotoPickerOptions::new()
                    .filter(rune::PhotoFilter::Images)
                    .unlimited()
                    .representation(rune::PhotoRepresentation::Compatible),
                |app: &mut NormieApp, res, tx| match res {
                    Ok(Some(handles)) => {
                        app.attach_composer_handles(&handles, Some(tx));
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if let Some(c) = app.composer.as_mut() {
                            c.error = Some(err.to_string());
                        }
                        app.version = app.version.wrapping_add(1);
                    }
                },
            );
            return 0;
        }
        match self.attachments.choose_photos() {
            Ok(handles) => self.attach_composer_handles(&handles, None),
            Err(err) => {
                if let Some(c) = self.composer.as_mut() {
                    c.error = Some(err);
                }
                self.version = self.version.wrapping_add(1);
                0
            }
        }
    }

    fn is_attachment_referenced_in_outbox(&self, payload: &AttachmentPayload) -> bool {
        let Some(ref path) = payload.path else {
            return false;
        };
        self.outbox_items.iter().any(|item| {
            item.message
                .attachments
                .iter()
                .any(|att| att.path.as_deref() == Some(path.as_str()))
        })
    }

    /// Removes attachment at `index` from the active Composer.
    pub fn remove_composer_attachment(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        let removed = {
            let Some(c) = self.composer.as_mut() else {
                return false;
            };
            if index >= c.attachments.len() {
                return false;
            }
            let removed = c.attachments.remove(index);
            c.error = None;
            removed
        };
        if !self.is_attachment_referenced_in_outbox(&removed) {
            self.attachments.remove_staged_file(&removed);
        }
        self.mark_composer_dirty(tx);
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Cleans up stale Composer staged attachment files no longer referenced by active Composer,
    /// saved `Drafts`, or pending `Outbox` items.
    pub fn cleanup_stale_composer_attachments(&self) {
        let active = self
            .composer
            .as_ref()
            .map_or(&[][..], |c| c.attachments.as_slice());
        self.attachments
            .cleanup_stale_staged_files(&self.store, active);
    }

    /// Discards the active Composer draft from SQLite (and queues server Drafts deletion) and closes Composer.
    pub fn discard_composer(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(composer) = self.composer.take() else {
            return false;
        };
        for att in &composer.attachments {
            if !self.is_attachment_referenced_in_outbox(att) {
                self.attachments.remove_staged_file(att);
            }
        }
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

        let now_ms = normie_core::current_epoch_ms();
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
        let _ = self.reconcile_scheduled_notifications();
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

    /// Opens the shared `WhenPicker` modal in `Send Later` mode for the active Composer.
    pub fn open_composer_send_later(&mut self, _tx: Option<&mut Tx>) -> bool {
        if self.composer.is_none() {
            return false;
        }
        self.when_picker
            .open_mode(WhenPickerMode::SendLater, normie_core::current_epoch_ms());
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
            .open_mode(WhenPickerMode::Reminder, normie_core::current_epoch_ms());
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Closes `WhenPicker` and restores focus to Composer or Reader as appropriate.
    pub fn close_when_picker(&mut self, mut tx: Option<&mut Tx>) {
        if !self.when_picker.open {
            return;
        }
        let was_reader_modal = matches!(
            self.when_picker.mode,
            WhenPickerMode::Snooze { .. } | WhenPickerMode::ThreadReminder { .. }
        );
        self.when_picker.close();
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        if self.composer.is_some() {
            if let Some(tx_ref) = tx.as_deref_mut() {
                tx_ref.focus("composer-body", false);
            }
        } else if was_reader_modal {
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
    pub fn pick_when_picker(&mut self, at_ms: i64, mut tx: Option<&mut Tx>) -> bool {
        if !self.when_picker.open {
            return false;
        }
        let mode = self.when_picker.mode.clone();
        self.when_picker.close();
        self.resolver.reset();
        match mode {
            WhenPickerMode::Snooze { thread_key } => {
                if let Some(tx_ref) = tx.as_deref_mut() {
                    tx_ref.haptic(rune::Haptic::Notify(rune::HapticOutcome::Success));
                }
                self.snooze_thread(&thread_key, at_ms, tx)
            }
            WhenPickerMode::SendLater => self.send_composer_at(Some(at_ms), tx),
            WhenPickerMode::Reminder => {
                if let Some(c) = self.composer.as_mut() {
                    c.remind_at = Some(at_ms);
                    c.remind_shown_at = normie_core::current_epoch_ms();
                }
                self.version = self.version.wrapping_add(1);
                if let Some(tx_ref) = tx {
                    tx_ref.focus("composer-body", false);
                }
                true
            }
            WhenPickerMode::ThreadReminder {
                account_id,
                thread_key,
                message_id,
            } => {
                if let Some(tx_ref) = tx.as_deref_mut() {
                    tx_ref.haptic(rune::Haptic::Notify(rune::HapticOutcome::Success));
                }
                self.set_thread_reminder(&account_id, &thread_key, &message_id, at_ms, tx)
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
        let _ = self.reconcile_scheduled_notifications();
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
        self.outbox_clock_ms = normie_core::current_epoch_ms();
        self.cleanup_stale_composer_attachments();
        if let Some(ref handler) = self.outbox_bg_task_handler {
            handler(has_pending_immediate_outbox_items(&self.outbox_items));
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Advances the `Outbox` undo-send countdown clock while queued items are waiting.
    pub fn poll_outbox_clock(&mut self, tx: &mut Tx) -> bool {
        if self.outbox_items.is_empty() {
            return false;
        }
        let now_ms = normie_core::current_epoch_ms();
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

    /// Reloads `snippets.json` from `path`, updating `snippets` and `snippet_problems`.
    pub fn reload_snippets_from_path(&mut self, path: &Path) {
        let parsed = load_snippets_file(path);
        self.snippets = parsed.snippets;
        self.snippet_problems = parsed.problems;
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn persist_snippets(&self, next: &[Snippet]) -> Result<(), String> {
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
}
